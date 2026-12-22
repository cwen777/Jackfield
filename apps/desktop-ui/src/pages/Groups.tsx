import { useCallback, useEffect, useMemo, useState, type FormEvent } from 'react';
import { api, createModelGroup, deleteModelGroup, listModelGroups, updateModelGroup } from '../api/client';
import type {
  CreateModelGroupInput,
  ModelCatalogEntry,
  ModelGroup,
  Provider,
  UpdateModelGroupInput,
} from '../api/types';
import { Badge } from '../components/Badge';
import Modal from '../components/Modal';
import ModelChecklist, { type ChecklistItem } from '../components/ModelChecklist';
import Table, { type Column } from '../components/Table';
import {
  buildProviderNameMap,
  errorMessage,
  formatModelQualified,
  formatTime,
} from '../format';

type Notice = { tone: 'success' | 'error' | 'warning' | 'info'; text: string } | null;
type ModalTarget = { mode: 'create' } | { mode: 'edit'; group: ModelGroup } | null;

const MAX_DESCRIPTION_CHARS = 2000;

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

function GroupModal({
  target,
  models,
  providerMap,
  onClose,
  onSaved,
}: {
  target: { mode: 'create' } | { mode: 'edit'; group: ModelGroup };
  models: ModelCatalogEntry[];
  providerMap: Map<string, string>;
  onClose: () => void;
  onSaved: (message: string) => Promise<void>;
}) {
  const editing = target.mode === 'edit' ? target.group : null;
  const [name, setName] = useState(editing?.name ?? '');
  const [description, setDescription] = useState(editing?.description ?? '');
  const [modelIds, setModelIds] = useState<string[]>(editing?.model_ids ?? []);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const items = useMemo(() => buildModelItems(models, providerMap), [models, providerMap]);

  async function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setError(null);
    const trimmedName = name.trim();
    if (!trimmedName) {
      setError('名称不能为空');
      return;
    }
    const trimmedDescription = description.trim();
    if (Array.from(trimmedDescription).length > MAX_DESCRIPTION_CHARS) {
      setError(`描述不能超过 ${MAX_DESCRIPTION_CHARS} 个字符`);
      return;
    }
    const validIds = new Set(models.map((model) => model.id));
    const selectedIds = modelIds.filter((id) => validIds.has(id));

    setBusy(true);
    try {
      if (editing) {
        const patch: UpdateModelGroupInput = {
          name: trimmedName,
          description: trimmedDescription,
          model_ids: selectedIds,
        };
        await updateModelGroup(editing.id, patch);
        await onSaved(`已保存分组「${trimmedName}」`);
      } else {
        const input: CreateModelGroupInput = {
          name: trimmedName,
          description: trimmedDescription,
          model_ids: selectedIds,
        };
        await createModelGroup(input);
        await onSaved(`已创建分组「${trimmedName}」`);
      }
      onClose();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <Modal title={editing ? `编辑分组 · ${editing.name}` : '新建模型分组'} onClose={onClose} wide>
      <form className="form" onSubmit={handleSubmit}>
        <div className="form-grid">
          <div className="form-field">
            <label htmlFor="group-name">名称</label>
            <input
              id="group-name"
              type="text"
              value={name}
              onChange={(event) => setName(event.target.value)}
              placeholder="如 日常对话"
              disabled={busy}
              autoFocus
            />
          </div>
          <div className="form-field form-field-full">
            <label htmlFor="group-description">描述（可选）</label>
            <textarea
              id="group-description"
              rows={3}
              value={description}
              onChange={(event) => setDescription(event.target.value)}
              placeholder="说明该分组包含哪些模型、适合哪些客户端使用"
              disabled={busy}
            />
            <span className="field-hint">
              最多 {MAX_DESCRIPTION_CHARS} 个字符。绑定该分组的虚拟密钥可调用分组内全部模型。
            </span>
          </div>
        </div>
        <div className="form-field">
          <span className="field-label">分组模型</span>
          <ModelChecklist
            items={items}
            selected={modelIds}
            onChange={setModelIds}
            disabled={busy}
            emptyText="暂无模型，请先在「模型」页面创建或从供应商发现导入模型。"
          />
          <span className="field-hint">
            生效模型 = 分组模型 ∪ 虚拟密钥的附加白名单；分组为空时仅附加白名单中的模型可用。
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

export default function Groups() {
  const [groups, setGroups] = useState<ModelGroup[]>([]);
  const [models, setModels] = useState<ModelCatalogEntry[]>([]);
  const [providers, setProviders] = useState<Provider[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<Notice>(null);
  const [modalTarget, setModalTarget] = useState<ModalTarget>(null);
  const [rowBusy, setRowBusy] = useState<Record<number, boolean>>({});

  const loadGroups = useCallback(async () => {
    try {
      setGroups(await listModelGroups());
      setError(null);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setLoading(false);
    }
  }, []);

  const loadModels = useCallback(async () => {
    try {
      setModels(await api.get<ModelCatalogEntry[]>('/api/models'));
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
    void loadGroups();
    void loadModels();
    void loadProviders();
  }, [loadGroups, loadModels, loadProviders]);

  const providerNameMap = useMemo(() => buildProviderNameMap(providers), [providers]);

  const modelNames = useMemo(() => {
    const map = new Map<string, string>();
    for (const model of models) {
      const provider =
        providerNameMap.get(model.provider_id) ?? (model.provider_id || '未知供应商');
      map.set(model.id, formatModelQualified(provider, model.public_name));
    }
    return map;
  }, [models, providerNameMap]);

  const columns: Column<ModelGroup>[] = [
    {
      key: 'name',
      header: '名称',
      render: (group) => (
        <div className="section">
          <span className="strong">{group.name}</span>
          <span className="muted small">#{group.id}</span>
        </div>
      ),
    },
    {
      key: 'description',
      header: '描述',
      render: (group) =>
        group.description ? (
          <span className="small">{group.description}</span>
        ) : (
          <span className="muted">—</span>
        ),
    },
    {
      key: 'models',
      header: '模型',
      render: (group) => {
        const names = group.model_ids.map((id) => modelNames.get(id) ?? id);
        const preview = names.slice(0, 3).join(', ');
        return (
          <div className="section">
            <div className="inline">
              <Badge tone={group.model_count > 0 ? 'accent' : 'neutral'}>
                {group.model_count} 个模型
              </Badge>
            </div>
            {names.length > 0 ? (
              <span className="small muted" title={names.join(', ')}>
                {preview}
                {names.length > 3 ? ` … +${names.length - 3}` : ''}
              </span>
            ) : (
              <span className="muted small">（空）</span>
            )}
          </div>
        );
      },
    },
    {
      key: 'updated',
      header: '更新时间',
      className: 'nowrap',
      render: (group) => formatTime(group.updated_at),
    },
    {
      key: 'actions',
      header: '操作',
      className: 'nowrap',
      render: (group) => (
        <div className="table-actions">
          <button
            type="button"
            className="btn btn-sm"
            disabled={rowBusy[group.id] === true}
            onClick={() => setModalTarget({ mode: 'edit', group })}
          >
            编辑
          </button>
          <button
            type="button"
            className="btn btn-sm btn-danger"
            disabled={rowBusy[group.id] === true}
            onClick={() => void handleDelete(group)}
          >
            删除
          </button>
        </div>
      ),
    },
  ];

  async function handleDelete(group: ModelGroup) {
    if (
      !window.confirm(
        `确认删除分组「${group.name}」？已绑定该分组的虚拟密钥将失去分组带来的模型授权。`,
      )
    ) {
      return;
    }
    setRowBusy((prev) => ({ ...prev, [group.id]: true }));
    try {
      await deleteModelGroup(group.id);
      setNotice({ tone: 'success', text: `已删除分组「${group.name}」` });
      await loadGroups();
    } catch (err) {
      setNotice({ tone: 'error', text: errorMessage(err) });
    } finally {
      setRowBusy((prev) => {
        const next = { ...prev };
        delete next[group.id];
        return next;
      });
    }
  }

  return (
    <div className="page">
      <div className="page-header">
        <div className="page-actions">
          <button
            type="button"
            className="btn"
            onClick={() => {
              void loadGroups();
              void loadModels();
              void loadProviders();
            }}
          >
            刷新
          </button>
          <button
            type="button"
            className="btn btn-primary"
            onClick={() => setModalTarget({ mode: 'create' })}
          >
            新建分组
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
            rows={groups}
            rowKey={(group) => String(group.id)}
            emptyText="尚未创建模型分组，点击右上角“新建分组”。"
          />
        )}
      </div>

      {modalTarget ? (
        <GroupModal
          key={modalTarget.mode === 'edit' ? modalTarget.group.id : 'new'}
          target={modalTarget}
          models={models}
          providerMap={providerNameMap}
          onClose={() => setModalTarget(null)}
          onSaved={async (message) => {
            setNotice({ tone: 'success', text: message });
            await loadGroups();
          }}
        />
      ) : null}
    </div>
  );
}
