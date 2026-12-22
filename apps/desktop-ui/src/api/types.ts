export type KeyStrategy = 'round_robin' | 'weighted' | 'failover';
export type ModelSource = 'manual' | 'discovered';
export type RequestOutcome =
  | 'success'
  | 'error'
  | 'client_abort'
  | 'timeout'
  | 'cancelled_shutdown'
  | 'in_progress';
export type UsageSource = 'upstream' | 'estimate' | 'none';
export type ProxyMode = 'direct' | 'clash' | 'manual';

export interface ApiErrorEnvelope {
  error: {
    message: string;
    type: string;
    code: string;
    request_id: string;
  };
}

export interface HealthResponse {
  ok: boolean;
  version: string;
}

export interface LoginResponse {
  ok: boolean;
}

export interface RotateTokenResponse {
  token: string;
}

export interface ServerInfo {
  base_url: string;
  admin_token_file: string;
  version: string;
}

export interface ProviderKey {
  id: string;
  provider_id: string;
  label: string;
  key_hint: string;
  weight: number;
  enabled: boolean;
  cooldown_until: number;
  last_error_code: number | null;
  created_at: number;
  updated_at: number;
}

export interface Provider {
  id: string;
  name: string;
  base_url: string;
  enabled: boolean;
  key_strategy: KeyStrategy;
  timeout_ms: number;
  max_retries: number;
  max_concurrency: number | null;
  proxy_mode: ProxyMode;
  proxy_url: string | null;
  proxy_username: string | null;
  has_proxy_password: boolean;
  created_at: number;
  updated_at: number;
  keys: ProviderKey[];
}

export interface ApiKeyInput {
  label: string;
  api_key: string;
  weight?: number;
}

export interface CreateProviderInput {
  name: string;
  base_url: string;
  enabled?: boolean;
  key_strategy?: KeyStrategy;
  timeout_ms?: number;
  max_retries?: number;
  max_concurrency?: number | null;
  proxy_mode?: ProxyMode;
  proxy_url?: string | null;
  proxy_username?: string | null;
  proxy_password?: string | null;
  api_keys?: ApiKeyInput[];
}

export interface UpdateProviderInput {
  name?: string;
  base_url?: string;
  enabled?: boolean;
  key_strategy?: KeyStrategy;
  timeout_ms?: number;
  max_retries?: number;
  max_concurrency?: number | null;
  proxy_mode?: ProxyMode;
  proxy_url?: string | null;
  proxy_username?: string | null;
  proxy_password?: string | null;
}

export interface CreateKeyInput {
  label: string;
  api_key: string;
  weight?: number;
}

export interface UpdateKeyInput {
  label?: string;
  weight?: number;
  enabled?: boolean;
  api_key?: string;
}

export interface TestResult {
  ok: boolean;
  status: number | null;
  latency_ms: number;
  error?: string;
}

export interface DiscoverInput {
  import?: boolean;
  default_enabled?: boolean;
}

export interface DiscoveredModelDetail {
  id: string;
  context_window: number;
  max_output_tokens: number | null;
  input_modalities: string[] | null;
  output_modalities: string[] | null;
  context_source: string;
  max_output_source: string | null;
  discovered_meta: unknown;
}

export interface DiscoverResponse {
  models: string[];
  details: DiscoveredModelDetail[];
  imported: ModelCatalogEntry[];
}

export interface EnrichModelsResult {
  scanned: number;
  updated: number;
}

export interface ModelCatalogEntry {
  id: string;
  public_name: string;
  provider_id: string;
  upstream_name: string;
  enabled: boolean;
  context_window: number | null;
  max_output_tokens: number | null;
  input_modalities: unknown;
  output_modalities: unknown;
  capabilities: unknown;
  pricing: unknown;
  source: ModelSource;
  discovered_meta: unknown;
  created_at: number;
  updated_at: number;
}

export interface CreateModelInput {
  public_name: string;
  provider_id: string;
  upstream_name: string;
  enabled?: boolean;
  context_window?: number | null;
  max_output_tokens?: number | null;
  input_modalities?: string[] | null;
  output_modalities?: string[] | null;
  capabilities?: Record<string, unknown> | null;
  pricing?: Record<string, unknown> | null;
  source?: ModelSource;
  discovered_meta?: unknown;
}

export interface UpdateModelInput {
  public_name?: string;
  provider_id?: string;
  upstream_name?: string;
  enabled?: boolean;
  context_window?: number | null;
  max_output_tokens?: number | null;
  input_modalities?: string[] | null;
  output_modalities?: string[] | null;
  capabilities?: Record<string, unknown> | null;
  pricing?: Record<string, unknown> | null;
  source?: ModelSource;
}

export interface VirtualKey {
  id: string;
  name: string;
  key_prefix: string;
  key_hint: string;
  enabled: boolean;
  expires_at: number | null;
  created_at: number;
  updated_at: number;
  last_used_at: number | null;
  allowed_model_ids: string[];
  allowed_models: string[];
  group_id: number | null;
  group_name: string | null;
  has_plaintext: boolean;
  active_concurrency: number;
}

export interface CreatedVirtualKey extends VirtualKey {
  key: string;
}

export interface RevealedVirtualKey {
  key: string;
}

export interface CreateVirtualKeyInput {
  name: string;
  expires_at?: number | null;
  allowed_model_ids?: string[];
  enabled?: boolean;
  group_id?: number | null;
}

export interface UpdateVirtualKeyInput {
  name?: string;
  enabled?: boolean;
  expires_at?: number | null;
  group_id?: number | null;
}

export interface ModelGroup {
  id: number;
  name: string;
  description: string;
  model_ids: string[];
  model_count: number;
  created_at: number;
  updated_at: number;
}

export interface CreateModelGroupInput {
  name: string;
  description?: string;
  model_ids?: string[];
}

export interface UpdateModelGroupInput {
  name?: string;
  description?: string;
  model_ids?: string[];
}

export interface RetryAttempt {
  attempt: number;
  provider_id: string;
  key_id?: string;
  key_hint: string;
  status: number | null;
  error_code: string | null;
  latency_ms: number;
}

export interface LogItem {
  id: string;
  seq: number;
  virtual_key_id: string | null;
  virtual_key_name: string | null;
  provider_id: string | null;
  provider_name: string | null;
  model_id: string | null;
  public_model: string | null;
  upstream_model: string | null;
  endpoint: string;
  stream: boolean;
  started_at: number;
  finished_at: number | null;
  total_latency_ms: number | null;
  upstream_headers_ms: number | null;
  ttft_ms: number | null;
  retry_count: number;
  http_status: number | null;
  upstream_status: number | null;
  outcome: RequestOutcome;
  error_code: string | null;
  error_message: string | null;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  reasoning_tokens: number;
  usage_estimated: boolean;
  usage_source: UsageSource;
  retry_chain_count: number;
  cache_hit_rate: number | null;
  output_tps: number | null;
}

export interface LogDetail extends LogItem {
  retry_chain: RetryAttempt[];
}

export interface LogsResponse {
  items: LogItem[];
  next_before_seq: number | null;
}

export interface LogsQuery {
  limit?: number;
  before_seq?: number;
  after_seq?: number;
  outcome?: string;
  provider_id?: string;
  model?: string;
  virtual_key_id?: string;
  status?: number;
  error_code?: string;
  from?: number;
  to?: number;
  stream?: boolean;
}

export interface OverviewPoint {
  bucket_start_ms: number;
  request_count: number;
  success_count: number;
  error_count: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  reasoning_tokens: number;
  estimated_count: number;
  retry_total: number;
  latency_avg_ms: number | null;
  latency_max_ms: number;
  ttft_avg_ms: number | null;
  headers_avg_ms: number | null;
}

export interface BreakdownRow {
  key: string;
  label: string;
  request_count: number;
  success_count: number;
  error_count: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  reasoning_tokens: number;
  estimated_count: number;
  retry_total: number;
  latency_sum_ms: number;
  latency_max_ms: number;
  latency_avg_ms: number | null;
}

export type BreakdownGroupBy = 'provider' | 'model' | 'virtual_key' | 'outcome' | 'error_code';

export interface Settings {
  bind: string;
  log_retention_days: number;
  max_concurrency: number;
  queue_timeout_ms: number;
  usage_batch_size: number;
}

export interface UpdateSettingsInput {
  bind?: string;
  log_retention_days?: number;
  max_concurrency?: number;
  queue_timeout_ms?: number;
  usage_batch_size?: number;
}

export interface UpdateSettingsResponse extends Settings {
  restart_required: string[];
}

export interface ClashStatus {
  detected: boolean;
  config_dir: string | null;
  listener_name: string;
  listener_port: number;
  listener_group: string | null;
  listener_healthy: boolean;
  proxy_active: boolean;
  system_proxy_enabled: boolean;
  tun_enabled: boolean;
  mode: string | null;
  mihomo_version: string | null;
  group_current_node: string | null;
  controller_available: boolean;
  error: string | null;
}