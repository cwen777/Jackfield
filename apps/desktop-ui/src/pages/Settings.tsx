import { useCallback, useEffect, useState, type FormEvent } from 'react';
import {
  api,
  getClashStatus,
  getHealth,
  getServerInfo,
  rotateAdminToken,
  setToken,
} from '../api/client';
import type {
  ClashStatus,
  HealthResponse,
  ServerInfo,
  Settings as SettingsData,
  UpdateSettingsResponse,
} from '../api/types';
import { Badge } from '../components/Badge';
import Modal from '../components/Modal';
import { copyText, errorMessage } from '../format';

type Notice = { tone: 'success' | 'error' | 'warning' | 'info'; text: string } | null;

interface SettingsForm {
  bind: string;
  log_retention_days: string;
  max_concurrency: string;
  queue_timeout_ms: string;
  usage_batch_size: string;
}

function settingsToForm(settings: SettingsData): SettingsForm {
  return {
    bind: settings.bind,
    log_retention_days: String(settings.log_retention_days),
    max_concurrency: String(settings.max_concurrency),
    queue_timeout_ms: String(settings.queue_timeout_ms),
    usage_batch_size: String(settings.usage_batch_size),
  };
}

function parentDir(path: string): string {
  const index = Math.max(path.lastIndexOf('/'), path.lastIndexOf('\\'));
  return index > 0 ? path.slice(0, index) : path;
}

function clashModeLabel(mode: string | null): string {
  switch (mode) {
    case 'rule':
      return '规则模式';
    case 'global':
      return '全局模式';
    case 'direct':
      return '直连模式';
    case null:
      return '—';
    default:
      return mode;
  }
}

export default function Settings() {
  const [form, setForm] = useState<SettingsForm>({
    bind: '',
    log_retention_days: '',
    max_concurrency: '',
    queue_timeout_ms: '',
    usage_batch_size: '',
  });
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<Notice>(null);
  const [restartRequired, setRestartRequired] = useState<string[]>([]);
  const [health, setHealth] = useState<HealthResponse | null>(null);
  const [serverInfo, setServerInfo] = useState<ServerInfo | null>(null);
  const [rotating, setRotating] = useState(false);
  const [newToken, setNewToken] = useState<string | null>(null);
  const [copyState, setCopyState] = useState<'none' | 'ok' | 'fail'>('none');
  const [clash, setClash] = useState<ClashStatus | null>(null);
  const [clashLoading, setClashLoading] = useState(true);
  const [clashError, setClashError] = useState<string | null>(null);

  const loadClash = useCallback(async (refresh: boolean) => {
    setClashLoading(true);
    setClashError(null);
    try {
      setClash(await getClashStatus(refresh));
    } catch (err) {
      setClashError(errorMessage(err));
    } finally {
      setClashLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadClash(false);
  }, [loadClash]);

  useEffect(() => {
    let cancelled = false;
    api
      .get<SettingsData>('/api/settings')
      .then((settings) => {
        if (!cancelled) {
          setForm(settingsToForm(settings));
          setLoading(false);
        }
      })
      .catch((err) => {
        if (!cancelled) {
          setError(errorMessage(err));
          setLoading(false);
        }
      });
    getHealth()
      .then((response) => {
        if (!cancelled) {
          setHealth(response);
        }
      })
      .catch(() => {
        // Version info is informational; settings still work.
      });
    getServerInfo()
      .then((info) => {
        if (!cancelled) {
          setServerInfo(info);
        }
      })
      .catch(() => {
        // Browser mode: no Tauri server info.
      });
    return () => {
      cancelled = true;
    };
  }, []);

  function updateField<K extends keyof SettingsForm>(key: K, value: SettingsForm[K]) {
    setForm((prev) => ({ ...prev, [key]: value }));
  }

  async function handleSave(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setError(null);
    setNotice(null);

    const bind = form.bind.trim();
    if (!bind) {
      setError('监听地址不能为空');
      return;
    }
    const retention = Number(form.log_retention_days);
    if (!Number.isInteger(retention) || retention < 0) {
      setError('日志保留天数需为 >= 0 的整数（0 表示禁用清理）');
      return;
    }
    const maxConcurrency = Number(form.max_concurrency);
    if (!Number.isInteger(maxConcurrency) || maxConcurrency < 1) {
      setError('全局并发上限需为 >= 1 的整数');
      return;
    }
    const queueTimeout = Number(form.queue_timeout_ms);
    if (!Number.isInteger(queueTimeout) || queueTimeout < 0) {
      setError('并发等待超时需为 >= 0 的整数');
      return;
    }
    const batchSize = Number(form.usage_batch_size);
    if (!Number.isInteger(batchSize) || batchSize < 1) {
      setError('用量批量写入条数需为 >= 1 的整数');
      return;
    }

    setSaving(true);
    try {
      const response = await api.patch<UpdateSettingsResponse>('/api/settings', {
        bind,
        log_retention_days: retention,
        max_concurrency: maxConcurrency,
        queue_timeout_ms: queueTimeout,
        usage_batch_size: batchSize,
      });
      setForm(settingsToForm(response));
      setRestartRequired(response.restart_required ?? []);
      setNotice({ tone: 'success', text: '设置已保存' });
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setSaving(false);
    }
  }

  async function handleRotate() {
    if (
      !window.confirm(
        '轮换后旧管理令牌立即失效，当前会话将自动切换到新管理令牌。确认继续？',
      )
    ) {
      return;
    }
    setRotating(true);
    setError(null);
    try {
      const token = await rotateAdminToken();
      setToken(token);
      setCopyState('none');
      setNewToken(token);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setRotating(false);
    }
  }

  async function handleCopyToken() {
    if (!newToken) {
      return;
    }
    const ok = await copyText(newToken);
    setCopyState(ok ? 'ok' : 'fail');
  }

  const dataDir = serverInfo?.admin_token_file
    ? parentDir(serverInfo.admin_token_file)
    : '—';

  return (
    <div className="page">
      {error ? (
        <div className="notice notice-error">
          <span>{error}</span>
        </div>
      ) : null}
      {notice ? (
        <div className={`notice notice-${notice.tone}`}>
          <span>{notice.text}</span>
          <button type="button" className="notice-close" onClick={() => setNotice(null)}>
            ×
          </button>
        </div>
      ) : null}
      {restartRequired.length > 0 ? (
        <div className="notice notice-warning">
          <span>
            已保存的设置中有需要重启才能生效的项：{restartRequired
              .map((field) => (field === 'bind' ? '监听地址' : field))
              .join(', ')}。请重启内嵌服务 / 应用。
          </span>
          <button
            type="button"
            className="notice-close"
            onClick={() => setRestartRequired([])}
          >
            ×
          </button>
        </div>
      ) : null}

      <div className="card">
        <div className="card-header">
          <div className="card-title">服务设置</div>
        </div>
        {loading ? (
          <div className="loading-block">加载中…</div>
        ) : (
          <form className="form" onSubmit={handleSave}>
            <div className="form-grid">
              <div className="form-field form-field-full">
                <label htmlFor="settings-bind">
                  监听地址
                  <Badge tone="warning">需重启</Badge>
                </label>
                <input
                  id="settings-bind"
                  type="text"
                  value={form.bind}
                  onChange={(event) => updateField('bind', event.target.value)}
                  placeholder="127.0.0.1:8402"
                  disabled={saving}
                />
                <span className="field-hint">
                  仅允许 127.0.0.1 或 localhost + 端口；修改后需重启服务/应用才生效。
                </span>
              </div>
              <div className="form-field">
                <label htmlFor="settings-retention">日志保留天数</label>
                <input
                  id="settings-retention"
                  type="number"
                  min={0}
                  step={1}
                  value={form.log_retention_days}
                  onChange={(event) => updateField('log_retention_days', event.target.value)}
                  disabled={saving}
                />
                <span className="field-hint">0 表示禁用自动清理；汇总数据（usage_rollup）不删除。</span>
              </div>
              <div className="form-field">
                <label htmlFor="settings-max-concurrency">
                  全局并发上限
                </label>
                <input
                  id="settings-max-concurrency"
                  type="number"
                  min={1}
                  step={1}
                  value={form.max_concurrency}
                  onChange={(event) => updateField('max_concurrency', event.target.value)}
                  disabled={saving}
                />
                <span className="field-hint">全局信号量许可数。</span>
              </div>
              <div className="form-field">
                <label htmlFor="settings-queue-timeout">
                  并发等待超时（毫秒）
                </label>
                <input
                  id="settings-queue-timeout"
                  type="number"
                  min={0}
                  step={100}
                  value={form.queue_timeout_ms}
                  onChange={(event) => updateField('queue_timeout_ms', event.target.value)}
                  disabled={saving}
                />
                <span className="field-hint">超时后返回 503 concurrency_limited。</span>
              </div>
              <div className="form-field">
                <label htmlFor="settings-batch-size">用量批量写入条数</label>
                <input
                  id="settings-batch-size"
                  type="number"
                  min={1}
                  step={1}
                  value={form.usage_batch_size}
                  onChange={(event) => updateField('usage_batch_size', event.target.value)}
                  disabled={saving}
                />
                <span className="field-hint">用量写入线程每批刷盘的条数。</span>
              </div>
            </div>
            <div className="form-actions">
              <button type="submit" className="btn btn-primary" disabled={saving}>
                {saving ? '保存中…' : '保存设置'}
              </button>
            </div>
          </form>
        )}
      </div>

      <div className="card">
        <div className="card-header">
          <div className="card-title">VPN / Clash Verge</div>
          <button
            type="button"
            className="btn btn-sm"
            onClick={() => void loadClash(true)}
            disabled={clashLoading}
          >
            {clashLoading ? '检测中…' : '刷新检测'}
          </button>
        </div>
        {clashLoading && !clash ? (
          <div className="loading-block">正在检测 Clash Verge…</div>
        ) : clashError && !clash ? (
          <div className="notice notice-error">{clashError}</div>
        ) : clash ? (
          <div className="form">
            <div className="inline">
              {!clash.detected ? (
                <Badge tone="neutral">未检测到 Clash Verge</Badge>
              ) : clash.proxy_active ? (
                <Badge tone="success">Clash 代理已开启</Badge>
              ) : (
                <Badge tone="warning">Clash 代理未开启（走 Clash 的供应商会自动直连）</Badge>
              )}
            </div>
            {clashError ? <div className="notice notice-error">{clashError}</div> : null}
            <div className="info-grid">
              <div className="detail-item">
                <span className="detail-label">本地代理入口</span>
                <span className="detail-value">
                  <span className="mono">127.0.0.1:{clash.listener_port}</span>{' '}
                  <Badge tone={clash.listener_healthy ? 'success' : 'error'}>
                    {clash.listener_healthy ? '监听健康' : '监听不可用'}
                  </Badge>
                </span>
              </div>
              <div className="detail-item">
                <span className="detail-label">代理组</span>
                <span className="detail-value">{clash.listener_group ?? '—'}</span>
              </div>
              <div className="detail-item">
                <span className="detail-label">当前节点</span>
                <span className="detail-value">{clash.group_current_node ?? '—'}</span>
              </div>
              <div className="detail-item">
                <span className="detail-label">运行模式</span>
                <span className="detail-value">{clashModeLabel(clash.mode)}</span>
              </div>
              <div className="detail-item">
                <span className="detail-label">TUN 模式</span>
                <span className="detail-value">{clash.tun_enabled ? '开' : '关'}</span>
              </div>
              <div className="detail-item">
                <span className="detail-label">系统代理</span>
                <span className="detail-value">{clash.system_proxy_enabled ? '开' : '关'}</span>
              </div>
              <div className="detail-item">
                <span className="detail-label">Mihomo 版本</span>
                <span className="detail-value">{clash.mihomo_version ?? '—'}</span>
              </div>
              <div className="detail-item">
                <span className="detail-label">配置目录</span>
                <span
                  className="detail-value mono muted"
                  title={clash.config_dir ?? undefined}
                  style={{
                    display: 'block',
                    maxWidth: '100%',
                    overflow: 'hidden',
                    textOverflow: 'ellipsis',
                    whiteSpace: 'nowrap',
                  }}
                >
                  {clash.config_dir ?? '—'}
                </span>
              </div>
              {clash.error ? (
                <div className="detail-item">
                  <span className="detail-label">检测信息</span>
                  <span className="detail-value muted">{clash.error}</span>
                </div>
              ) : null}
            </div>
            <p className="field-hint">
              走 Clash 的供应商通过本地专用入口强制经当前选择节点，不受 Clash 规则模式影响；Clash 代理未开启（系统代理和 TUN 都关闭）时会自动直连；TUN 开启时直连流量也可能被系统路由接管。
            </p>
          </div>
        ) : null}
      </div>

      <div className="card">
        <div className="card-header">
          <div className="card-title">管理令牌</div>
        </div>
        <div className="form">
          <div className="notice notice-warning">
            轮换后旧管理令牌立即失效；新管理令牌仅显示一次，并会重写数据目录下的 admin-token.txt。
          </div>
          <div>
            <button
              type="button"
              className="btn btn-danger"
              onClick={() => void handleRotate()}
              disabled={rotating}
            >
              {rotating ? '轮换中…' : '轮换管理令牌'}
            </button>
          </div>
        </div>
      </div>

      <div className="card">
        <div className="card-header">
          <div className="card-title">本机信息</div>
        </div>
        <div className="info-grid">
          <div className="detail-item">
            <span className="detail-label">版本</span>
            <span className="detail-value">
              {health?.version ?? serverInfo?.version ?? '—'}{' '}
              {health ? <Badge tone="success">服务正常</Badge> : <Badge tone="neutral">未知</Badge>}
            </span>
          </div>
          <div className="detail-item">
            <span className="detail-label">服务地址</span>
            <span className="detail-value mono">
              {serverInfo?.base_url ?? '—（浏览器模式，默认 http://127.0.0.1:8402）'}
            </span>
          </div>
          <div className="detail-item">
            <span className="detail-label">管理令牌文件</span>
            <span className="detail-value mono break-all">
              {serverInfo?.admin_token_file ?? '仅桌面应用（get_server_info）可读取'}
            </span>
          </div>
          <div className="detail-item">
            <span className="detail-label">数据目录（由管理令牌文件推导）</span>
            <span className="detail-value mono break-all">{dataDir}</span>
          </div>
        </div>
        <p className="field-hint" style={{ marginTop: 10 }}>
          浏览器开发模式下 Tauri 的 get_server_info 不可用，仅显示 /api/health 提供的版本信息。
        </p>
      </div>

      {newToken ? (
        <Modal
          title="新的管理令牌"
          onClose={() => {
            setNewToken(null);
            setCopyState('none');
          }}
        >
          <div className="form">
            <div className="notice notice-warning">
              新管理令牌仅显示这一次。当前会话已切换为新管理令牌，请立即复制保存；关闭后无法再次查看。
            </div>
            <div className="secret-box">{newToken}</div>
            <div className="secret-actions">
              <button
                type="button"
                className="btn btn-primary"
                onClick={() => void handleCopyToken()}
              >
                {copyState === 'ok' ? '已复制' : '复制'}
              </button>
              {copyState === 'fail' ? (
                <span className="form-error">复制失败，请手动选中上方文本复制</span>
              ) : null}
            </div>
            <div className="form-actions">
              <button
                type="button"
                className="btn"
                onClick={() => {
                  setNewToken(null);
                  setCopyState('none');
                }}
              >
                我已保存，关闭
              </button>
            </div>
          </div>
        </Modal>
      ) : null}
    </div>
  );
}