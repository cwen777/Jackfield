import { invoke, isTauri } from '@tauri-apps/api/core';
import type {
  ApiErrorEnvelope,
  ClashStatus,
  CreateModelGroupInput,
  EnrichModelsResult,
  HealthResponse,
  LoginResponse,
  ModelGroup,
  RotateTokenResponse,
  ServerInfo,
  UpdateModelGroupInput,
} from './types';

const TOKEN_KEY = 'relay_admin_token';
const FALLBACK_BASE_URL = 'http://127.0.0.1:8402';

export type QueryValue = string | number | boolean | null | undefined;

export function getToken(): string | null {
  try {
    return localStorage.getItem(TOKEN_KEY);
  } catch {
    return null;
  }
}

export function setToken(token: string): void {
  try {
    localStorage.setItem(TOKEN_KEY, token);
  } catch {
    // Storage may be unavailable in private contexts; the app still works until reload.
  }
}

export function clearToken(): void {
  try {
    localStorage.removeItem(TOKEN_KEY);
  } catch {
    // ignore
  }
}

type UnauthorizedListener = () => void;
const unauthorizedListeners = new Set<UnauthorizedListener>();

export function onUnauthorized(listener: UnauthorizedListener): () => void {
  unauthorizedListeners.add(listener);
  return () => {
    unauthorizedListeners.delete(listener);
  };
}

export function isDesktop(): boolean {
  try {
    return isTauri();
  } catch {
    return false;
  }
}

let baseUrlPromise: Promise<string> | null = null;

async function resolveBaseUrl(): Promise<string> {
  if (isDesktop()) {
    try {
      const info = await invoke<ServerInfo>('get_server_info');
      if (info && typeof info.base_url === 'string' && info.base_url.trim() !== '') {
        return info.base_url.replace(/\/+$/, '');
      }
    } catch {
      // Command unavailable: fall back to the default local port.
    }
    return FALLBACK_BASE_URL;
  }
  return import.meta.env.DEV ? '' : FALLBACK_BASE_URL;
}

function getBaseUrl(): Promise<string> {
  if (!baseUrlPromise) {
    baseUrlPromise = resolveBaseUrl();
  }
  return baseUrlPromise;
}

export async function getServerInfo(): Promise<ServerInfo | null> {
  if (!isDesktop()) {
    return null;
  }
  try {
    return await invoke<ServerInfo>('get_server_info');
  } catch {
    return null;
  }
}

export async function readAdminToken(): Promise<string | null> {
  if (!isDesktop()) {
    return null;
  }
  try {
    const token = await invoke<string>('read_admin_token');
    if (typeof token !== 'string') {
      return null;
    }
    const trimmed = token.trim();
    return trimmed === '' ? null : trimmed;
  } catch {
    return null;
  }
}

export class ApiError extends Error {
  readonly status: number;
  readonly code: string;
  readonly type: string;
  readonly requestId: string;

  constructor(message: string, status: number, code = 'error', type = 'error', requestId = '') {
    super(message);
    this.name = 'ApiError';
    this.status = status;
    this.code = code;
    this.type = type;
    this.requestId = requestId;
  }
}

interface RequestOptions {
  body?: unknown;
  query?: Record<string, QueryValue>;
  auth?: boolean;
  signal?: AbortSignal;
}

function buildUrl(base: string, path: string, query?: Record<string, QueryValue>): string {
  const params = new URLSearchParams();
  if (query) {
    for (const [key, value] of Object.entries(query)) {
      if (value === undefined || value === null) {
        continue;
      }
      if (typeof value === 'string' && value === '') {
        continue;
      }
      params.append(key, String(value));
    }
  }
  const qs = params.toString();
  return `${base}${path}${qs ? `?${qs}` : ''}`;
}

async function parseResponseBody(res: Response): Promise<unknown> {
  if (res.status === 204) {
    return undefined;
  }
  const text = await res.text();
  if (text === '') {
    return undefined;
  }
  try {
    return JSON.parse(text) as unknown;
  } catch {
    return text;
  }
}

function extractEnvelope(payload: unknown): ApiErrorEnvelope['error'] | null {
  if (typeof payload !== 'object' || payload === null || !('error' in payload)) {
    return null;
  }
  const error = (payload as { error?: unknown }).error;
  if (typeof error !== 'object' || error === null) {
    return null;
  }
  return error as ApiErrorEnvelope['error'];
}

async function request<T>(method: string, path: string, options: RequestOptions = {}): Promise<T> {
  const { body, query, auth = true, signal } = options;
  const base = await getBaseUrl();
  const url = buildUrl(base, path, query);
  const headers: Record<string, string> = { Accept: 'application/json' };
  if (body !== undefined) {
    headers['Content-Type'] = 'application/json';
  }
  if (auth) {
    const token = getToken();
    if (token) {
      headers.Authorization = `Bearer ${token}`;
    }
  }

  let res: Response;
  try {
    res = await fetch(url, {
      method,
      headers,
      body: body !== undefined ? JSON.stringify(body) : undefined,
      signal,
    });
  } catch (err) {
    if (err instanceof DOMException && err.name === 'AbortError') {
      throw err;
    }
    throw new ApiError('无法连接到中转服务，请确认服务已启动', 0, 'network_error', 'network_error');
  }

  const payload = await parseResponseBody(res);
  if (!res.ok) {
    const envelope = extractEnvelope(payload);
    const message = envelope?.message || `请求失败（HTTP ${res.status}）`;
    const code = envelope?.code || `http_${res.status}`;
    const type = envelope?.type || 'http_error';
    const requestId = envelope?.request_id || res.headers.get('x-request-id') || '';
    if (res.status === 401 && auth) {
      clearToken();
      for (const listener of unauthorizedListeners) {
        try {
          listener();
        } catch {
          // ignore listener failures
        }
      }
    }
    throw new ApiError(message, res.status, code, type, requestId);
  }
  return payload as T;
}

export const api = {
  get: <T>(
    path: string,
    query?: Record<string, QueryValue>,
    options?: Pick<RequestOptions, 'auth' | 'signal'>,
  ) => request<T>('GET', path, { query, ...options }),
  post: <T>(path: string, body?: unknown, options?: RequestOptions) =>
    request<T>('POST', path, { body, ...options }),
  patch: <T>(path: string, body?: unknown, options?: RequestOptions) =>
    request<T>('PATCH', path, { body, ...options }),
  put: <T>(path: string, body?: unknown, options?: RequestOptions) =>
    request<T>('PUT', path, { body, ...options }),
  del: <T>(path: string, options?: RequestOptions) => request<T>('DELETE', path, options),
};

export async function login(token: string): Promise<LoginResponse> {
  return request<LoginResponse>('POST', '/api/auth/login', {
    body: { token: token.trim() },
    auth: false,
  });
}

export async function logout(): Promise<void> {
  try {
    await request<unknown>('POST', '/api/auth/logout', { body: {} });
  } catch {
    // Logout is best-effort; local token is cleared by the caller.
  }
}

export async function rotateAdminToken(): Promise<string> {
  const result = await request<RotateTokenResponse>('POST', '/api/auth/rotate-token', {
    body: {},
  });
  return result.token;
}

export async function getHealth(): Promise<HealthResponse> {
  return request<HealthResponse>('GET', '/api/health', { auth: false });
}

export async function enrichModels(): Promise<EnrichModelsResult> {
  return request<EnrichModelsResult>('POST', '/api/models/enrich', { body: {} });
}

export async function getClashStatus(refresh = false): Promise<ClashStatus> {
  return request<ClashStatus>('GET', '/api/network/clash', {
    query: refresh ? { refresh: true } : undefined,
  });
}

export async function listModelGroups(): Promise<ModelGroup[]> {
  return request<ModelGroup[]>('GET', '/api/model-groups');
}

export async function getModelGroup(id: number): Promise<ModelGroup> {
  return request<ModelGroup>('GET', `/api/model-groups/${id}`);
}

export async function createModelGroup(input: CreateModelGroupInput): Promise<ModelGroup> {
  return request<ModelGroup>('POST', '/api/model-groups', { body: input });
}

export async function updateModelGroup(
  id: number,
  input: UpdateModelGroupInput,
): Promise<ModelGroup> {
  return request<ModelGroup>('PATCH', `/api/model-groups/${id}`, { body: input });
}

export async function deleteModelGroup(id: number): Promise<void> {
  await request<undefined>('DELETE', `/api/model-groups/${id}`);
}