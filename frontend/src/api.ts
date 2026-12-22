import { axiosInstance } from '@/api/axios.ts';

const baseUrl = '/api/admin/extensions/dev.hungernet.serverexperiments';

/** Matches superusers only: they pass every check, and no role can hold a permission the panel does not know. */
export const SUPERUSER = 'server-experiments.superuser';

export const experimentsKey = ['admin', 'server-experiments'] as const;

export type ExperimentStatus = 'creating' | 'review' | 'ready' | 'failed' | 'deleting' | 'deleted';
export type ServerState = 'offline' | 'starting' | 'stopping' | 'running';
export type PowerAction = 'start' | 'stop' | 'restart' | 'kill';
export type FindingKind =
  | 'discord_webhook'
  | 'discord_token'
  | 'database'
  | 'secret'
  | 'endpoint'
  | 'port'
  | 'offline_mode'
  | 'rcon';

export interface Finding {
  id: string;
  location: 'file' | 'variable';
  target: string;
  line: number;
  key: string;
  kind: FindingKind;
  preview: string;
  suggestion: string;
  state: 'open' | 'fixed' | 'kept';
}

export interface Experiment {
  uuid: string;
  name: string;
  notes: string;
  status: ExperimentStatus;
  stage: 'preparing' | 'copying' | 'restoring' | 'reviewing' | null;
  error: string | null;
  server: { uuid: string; uuid_short: string; state: ServerState | null; suspended: boolean } | null;
  source: { uuid: string | null; name: string };
  node: { uuid: string | null; name: string };
  created_by: string;
  progress: { bytes: number; total: number };
  cancel_requested: boolean;
  open_findings: number;
  is_expired: boolean;
  created: string;
  approved: string | null;
  expires: string | null;
  ended: string | null;
}

export type CopySource = { type: 'files' } | { type: 'backup'; uuid: string };

export interface Limits {
  memory: number;
  cpu: number;
  disk: number;
}

export interface ExperimentDetails extends Experiment {
  plan: { source: CopySource; skip: string[]; fresh_worlds: string[]; limits: Limits };
  ports: { from: number; to: number }[];
  findings: Finding[];
  warnings: string[];
}

export interface Settings {
  max_experiments: number;
  default_expiry_days: number;
  disk_reserve_percent: number;
}

export interface SourceEntry {
  name: string;
  directory: boolean;
  size: number | null;
  world: boolean;
}

export interface SourceNode {
  uuid: string;
  name: string;
  maintenance: boolean;
  free_allocations: number;
  disk: { used: number; total: number } | null;
  memory: { used: number; total: number } | null;
}

export interface SourceDetails {
  source: {
    uuid: string;
    name: string;
    node_uuid: string;
    state: ServerState;
    problem: string | null;
    limits: Limits;
    allocations: number;
    mounts: number;
    databases: number;
    size: number;
    is_measured: boolean;
    entries: SourceEntry[];
    backups: { uuid: string; name: string; bytes: number; shared: boolean; node_uuid: string; created: string }[];
  };
  nodes: SourceNode[];
  settings: Settings;
}

export interface CreateExperiment {
  source_server: string;
  name: string;
  notes: string;
  node_uuid: string;
  source: CopySource;
  skip: string[];
  fresh_worlds: string[];
  limits: Limits;
  expires_in_days: number;
  ignore_disk_space: boolean;
}

export async function getExperiments(
  page: number,
  perPage: number,
  search: string,
  filter: 'active' | 'previous' | 'all',
  source?: string,
): Promise<Pagination<Experiment>> {
  const { data } = await axiosInstance.get(`${baseUrl}/experiments`, {
    params: { page, per_page: perPage, search: search || undefined, filter, source },
  });
  const { per_page, ...pagination } = data.experiments;

  return { ...pagination, perPage: per_page };
}

export async function getExperiment(uuid: string): Promise<ExperimentDetails> {
  return (await axiosInstance.get(`${baseUrl}/experiments/${uuid}`)).data.experiment;
}

export async function getSource(serverUuid: string): Promise<SourceDetails> {
  return (await axiosInstance.get(`${baseUrl}/sources/${serverUuid}`)).data;
}

export async function createExperiment(options: CreateExperiment): Promise<ExperimentDetails> {
  return (await axiosInstance.post(`${baseUrl}/experiments`, options)).data.experiment;
}

export async function updateExperiment(
  uuid: string,
  changes: { name?: string; notes?: string; expires_in_days?: number },
): Promise<void> {
  await axiosInstance.patch(`${baseUrl}/experiments/${uuid}`, changes);
}

export async function cancelExperiment(uuid: string): Promise<void> {
  await axiosInstance.post(`${baseUrl}/experiments/${uuid}/cancel`);
}

export async function sendPower(uuid: string, action: PowerAction): Promise<void> {
  await axiosInstance.post(`${baseUrl}/experiments/${uuid}/power`, { action });
}

export async function resolveFindings(uuid: string, action: 'fix' | 'keep' | 'reopen', ids: string[]): Promise<void> {
  await axiosInstance.post(`${baseUrl}/experiments/${uuid}/findings`, { action, ids });
}

export async function rescanExperiment(uuid: string): Promise<void> {
  await axiosInstance.post(`${baseUrl}/experiments/${uuid}/rescan`);
}

export async function approveExperiment(uuid: string, acceptOpen: boolean): Promise<void> {
  await axiosInstance.post(`${baseUrl}/experiments/${uuid}/approve`, { accept_open: acceptOpen });
}

export async function deleteExperiment(uuid: string, name: string, force: boolean): Promise<void> {
  await axiosInstance.delete(`${baseUrl}/experiments/${uuid}`, { data: { name, force } });
}

export async function getSettings(): Promise<Settings> {
  return (await axiosInstance.get(`${baseUrl}/settings`)).data.settings;
}

export async function updateSettings(settings: Settings): Promise<Settings> {
  return (await axiosInstance.put(`${baseUrl}/settings`, settings)).data.settings;
}
