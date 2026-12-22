import { useCallback, useEffect, useState } from 'react';
import {
  ApiError,
  api,
  clearToken,
  getToken,
  logout,
  onUnauthorized,
  setToken,
} from './api/client';
import { errorMessage } from './format';
import Groups from './pages/Groups';
import Login from './pages/Login';
import Logs from './pages/Logs';
import Models from './pages/Models';
import Overview from './pages/Overview';
import Providers from './pages/Providers';
import Settings from './pages/Settings';
import VirtualKeys from './pages/VirtualKeys';

type PageKey =
  | 'overview'
  | 'providers'
  | 'models'
  | 'groups'
  | 'vkeys'
  | 'logs'
  | 'settings';

const NAV_ITEMS: { key: PageKey; label: string; subtitle: string }[] = [
  { key: 'overview', label: '概览', subtitle: '用量指标、趋势与维度拆分，请求完成后最多约 200ms 落库' },
  { key: 'providers', label: '供应商', subtitle: '上游供应商、密钥、连通性测试与模型发现' },
  { key: 'models', label: '模型', subtitle: '模型目录、元数据；跨供应商同名时使用 供应商/模型 访问' },
  { key: 'groups', label: '分组', subtitle: '可复用的模型集合与虚拟密钥分组授权' },
  { key: 'vkeys', label: '虚拟密钥', subtitle: '下游凭证、模型分组与附加白名单，生效模型取并集' },
  { key: 'logs', label: '日志', subtitle: '请求记录与重试链详情，不存储请求/响应体' },
  { key: 'settings', label: '设置', subtitle: '服务配置、管理令牌轮换与本机信息' },
];

function NavIcon({ page }: { page: PageKey }) {
  const common = {
    width: 16,
    height: 16,
    viewBox: '0 0 24 24',
    fill: 'none',
    stroke: 'currentColor',
    strokeWidth: 1.7,
    strokeLinecap: 'round' as const,
    strokeLinejoin: 'round' as const,
    className: 'nav-icon',
    'aria-hidden': true,
  };
  switch (page) {
    case 'overview':
      return (
        <svg {...common}>
          <rect x="3" y="3" width="7" height="7" rx="1.5" />
          <rect x="14" y="3" width="7" height="7" rx="1.5" />
          <rect x="3" y="14" width="7" height="7" rx="1.5" />
          <rect x="14" y="14" width="7" height="7" rx="1.5" />
        </svg>
      );
    case 'providers':
      return (
        <svg {...common}>
          <rect x="3" y="4" width="18" height="7" rx="2" />
          <rect x="3" y="13" width="18" height="7" rx="2" />
          <path d="M7 7.5h.01M7 16.5h.01" />
        </svg>
      );
    case 'models':
      return (
        <svg {...common}>
          <path d="M12 3 20 7.5v9L12 21l-8-4.5v-9L12 3Z" />
          <path d="M4 7.5 12 12l8-4.5M12 12v9" />
        </svg>
      );
    case 'groups':
      return (
        <svg {...common}>
          <path d="m12 3 9 5-9 5-9-5 9-5Z" />
          <path d="m3 13 9 5 9-5" />
        </svg>
      );
    case 'vkeys':
      return (
        <svg {...common}>
          <circle cx="8" cy="15" r="4" />
          <path d="m11 12 8-8M17 6l3 3M14 9l2 2" />
        </svg>
      );
    case 'logs':
      return (
        <svg {...common}>
          <path d="M8 6h13M8 12h13M8 18h13M3 6h.01M3 12h.01M3 18h.01" />
        </svg>
      );
    case 'settings':
      return (
        <svg {...common}>
          <path d="M4 6h10M18 6h2M4 12h4M12 12h8M4 18h12M20 18h0" />
          <circle cx="16" cy="6" r="2" />
          <circle cx="10" cy="12" r="2" />
          <circle cx="18" cy="18" r="2" />
        </svg>
      );
  }
}

type AuthState = 'checking' | 'login' | 'ready' | 'disconnected';

export default function App() {
  const [authState, setAuthState] = useState<AuthState>('checking');
  const [page, setPage] = useState<PageKey>('overview');
  const [bootError, setBootError] = useState<string | null>(null);

  const checkSession = useCallback(async () => {
    if (!getToken()) {
      setAuthState('login');
      return;
    }
    setAuthState('checking');
    setBootError(null);
    try {
      await api.get<unknown>('/api/settings');
      setAuthState('ready');
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        setAuthState('login');
        return;
      }
      setBootError(errorMessage(err));
      setAuthState('disconnected');
    }
  }, []);

  useEffect(() => {
    const unsubscribe = onUnauthorized(() => {
      setAuthState('login');
    });
    void checkSession();
    return unsubscribe;
  }, [checkSession]);

  function handleLogin(token: string) {
    setToken(token);
    setPage('overview');
    setAuthState('ready');
  }

  async function handleLogout() {
    await logout();
    clearToken();
    setBootError(null);
    setAuthState('login');
  }

  if (authState === 'checking') {
    return (
      <div className="app-center">
        <div className="app-center-card">
          <div className="loading-block">正在检查登录状态…</div>
        </div>
      </div>
    );
  }

  if (authState === 'login') {
    return <Login onSuccess={handleLogin} />;
  }

  if (authState === 'disconnected') {
    return (
      <div className="app-center">
        <div className="app-center-card">
          <h1 className="page-title">无法连接中转服务</h1>
          <div className="notice notice-error">{bootError ?? '未知错误'}</div>
          <p className="muted small">
            请确认管理服务已启动并监听正确端口，然后重试。
          </p>
          <div className="form-actions">
            <button
              type="button"
              className="btn"
              onClick={() => {
                clearToken();
                setAuthState('login');
              }}
            >
              返回登录页
            </button>
            <button type="button" className="btn btn-primary" onClick={() => void checkSession()}>
              重试
            </button>
          </div>
        </div>
      </div>
    );
  }

  const current = NAV_ITEMS.find((item) => item.key === page) ?? NAV_ITEMS[0];

  return (
    <div className="app-shell">
      <aside className="sidebar">
        <div className="brand">
          <span className="brand-mark">J</span>
          <div>
            <div className="brand-title">Jackfield</div>
            <div className="brand-sub">本地 API 中转管理</div>
          </div>
        </div>
        <nav className="nav" aria-label="主导航">
          {NAV_ITEMS.map((item) => (
            <button
              key={item.key}
              type="button"
              className={`nav-item${page === item.key ? ' active' : ''}`}
              aria-current={page === item.key ? 'page' : undefined}
              onClick={() => setPage(item.key)}
            >
              <NavIcon page={item.key} />
              <span>{item.label}</span>
            </button>
          ))}
        </nav>
        <div className="sidebar-footer">
          <div className="sidebar-note">
            管理令牌（Admin Token）保存在本机 localStorage（relay_admin_token），不会写入日志或控制台。
          </div>
          <button type="button" className="sidebar-logout" onClick={() => void handleLogout()}>
            退出登录
          </button>
        </div>
      </aside>
      <div className="main">
        <header className="topbar">
          <div className="topbar-left">
            <span className="topbar-mark" aria-hidden="true">
              J
            </span>
            <nav className="breadcrumb" aria-label="面包屑">
              <span className="breadcrumb-root">Jackfield</span>
              <span className="breadcrumb-sep" aria-hidden="true">
                /
              </span>
              <span className="breadcrumb-current" aria-current="page">
                {current?.label}
              </span>
            </nav>
          </div>
          <div className="topbar-sub">{current?.subtitle}</div>
        </header>
        <main className="content">
          {page === 'overview' ? <Overview /> : null}
          {page === 'providers' ? <Providers /> : null}
          {page === 'models' ? <Models /> : null}
          {page === 'groups' ? <Groups /> : null}
          {page === 'vkeys' ? <VirtualKeys /> : null}
          {page === 'logs' ? <Logs /> : null}
          {page === 'settings' ? <Settings /> : null}
        </main>
      </div>
    </div>
  );
}