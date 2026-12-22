import { useEffect, useState, type FormEvent } from 'react';
import { ApiError, getHealth, getServerInfo, isDesktop, login, readAdminToken } from '../api/client';
import type { HealthResponse, ServerInfo } from '../api/types';
import { Badge } from '../components/Badge';
import { errorMessage } from '../format';

interface LoginProps {
  onSuccess: (token: string) => void;
}

export default function Login({ onSuccess }: LoginProps) {
  const [token, setToken] = useState('');
  const [busy, setBusy] = useState(false);
  const [reading, setReading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [info, setInfo] = useState<ServerInfo | null>(null);
  const [health, setHealth] = useState<HealthResponse | null>(null);
  const [healthError, setHealthError] = useState<string | null>(null);
  const desktop = isDesktop();

  useEffect(() => {
    let cancelled = false;
    getServerInfo()
      .then((value) => {
        if (!cancelled) {
          setInfo(value);
        }
      })
      .catch(() => {
        // Server info is optional; login still works with a pasted token.
      });
    getHealth()
      .then((value) => {
        if (!cancelled) {
          setHealth(value);
        }
      })
      .catch((err) => {
        if (!cancelled) {
          setHealthError(errorMessage(err));
        }
      });
    return () => {
      cancelled = true;
    };
  }, []);

  async function submit(rawToken: string) {
    const value = rawToken.trim();
    if (!value) {
      setError('请输入管理令牌');
      return;
    }
    setBusy(true);
    setError(null);
    try {
      await login(value);
      onSuccess(value);
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        setError('管理令牌无效，请检查后重试');
      } else {
        setError(errorMessage(err));
      }
    } finally {
      setBusy(false);
    }
  }

  function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    void submit(token);
  }

  async function handleReadLocal() {
    if (!desktop) {
      setError('仅桌面应用内可用，请手动粘贴管理令牌');
      return;
    }
    setReading(true);
    setError(null);
    try {
      const value = await readAdminToken();
      if (!value) {
        setError('未能从本机读取管理令牌文件，请手动粘贴');
        return;
      }
      setToken(value);
      await submit(value);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setReading(false);
    }
  }

  const disabled = busy || reading;

  return (
    <div className="login-page">
      <div className="login-card">
        <div className="login-header">
          <span className="brand-mark">R</span>
          <div>
            <h1 className="login-title">Jackfield 管理面板</h1>
            <p className="login-sub">本地 API 中转 · 使用管理令牌（Admin Token）登录</p>
          </div>
        </div>

        <div className="login-info">
          <span className="inline">
            服务状态：
            {health ? (
              <>
                <Badge tone="success">已连接</Badge>
                <span>版本 {health.version}</span>
              </>
            ) : healthError ? (
              <Badge tone="error">无法连接</Badge>
            ) : (
              <span>检测中…</span>
            )}
          </span>
          {healthError ? <span>{healthError}</span> : null}
          {info ? (
            <>
              <span>
                服务地址：<span className="mono">{info.base_url}</span>
              </span>
              <span>
                管理令牌文件：<span className="mono break-all">{info.admin_token_file}</span>
              </span>
            </>
          ) : null}
        </div>

        <form className="form" onSubmit={handleSubmit}>
          <div className="form-field">
            <label htmlFor="admin-token">管理令牌（Admin Token）</label>
            <input
              id="admin-token"
              type="password"
              value={token}
              onChange={(event) => setToken(event.target.value)}
              placeholder="粘贴 admin-token.txt 中的管理令牌"
              autoComplete="off"
              spellCheck={false}
              disabled={disabled}
              autoFocus
            />
            <span className="field-hint">
              {desktop
                ? '可点击“从本机读取”，或手动粘贴管理令牌。'
                : '浏览器开发模式请手动粘贴管理令牌（通常位于数据目录的 admin-token.txt）。'}
            </span>
          </div>
          {error ? <div className="notice notice-error">{error}</div> : null}
          <div className="form-actions">
            <button
              type="button"
              className="btn"
              onClick={() => void handleReadLocal()}
              disabled={disabled}
            >
              {reading ? '读取中…' : '从本机读取'}
            </button>
            <button type="submit" className="btn btn-primary" disabled={disabled}>
              {busy ? '登录中…' : '登录'}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}