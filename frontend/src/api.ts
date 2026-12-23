import { axiosInstance } from '@/api/axios.ts';

const baseUrl = '/api/admin/extensions/dev.hungernet.serverexperiments';

/** Matches superusers only: they pass every check, and no role can hold a permission the panel does not know. */
export const SUPERUSER = 'server-experiments.superuser';

export const experimentsKey = ['admin', 'server-experiments'] as const;
/** Kept apart, because refreshing an experiment should not compare all of its files again. */
export const changesKey = ['admin', 'server-experiment-changes'] as const;

/** Listing what can be applied compares both servers as well. */
export const candidatesKey = ['admin', 'server-experiment-candidates'] as const;

export const runsKey = ['admin', 'server-experiments', 'runs'] as const;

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

export type Verdict = 'success' | 'failure' | 'inconclusive';
export type Outcome = 'pending' | 'passed' | 'failed';
export type Change = 'added' | 'changed' | 'removed';

export interface TestResult {
  uuid: string;
  title: string;
  outcome: Outcome;
  details: string;
  created_by_name: string;
  created: string;
}

export type RunStatus = 'running' | 'passed' | 'failed' | 'cancelled';

export interface Chunk {
  dimension: string;
  x: number;
  z: number;
}

export interface ChunkResult extends Chunk {
  loaded: boolean | null;
  milliseconds: number | null;
  errors: number;
  message: string | null;
}

/** One kind of problem in a log. The signature stays the same between runs. */
export interface Issue {
  signature: string;
  severity: 'error' | 'warning';
  title: string;
  exception: string | null;
  origin: string | null;
  detail: string;
  count: number;
  is_mod_problem: boolean;
}

export interface RunReport {
  startup_ms: number | null;
  watched_seconds: number;
  memory_peak_bytes: number;
  memory_limit_bytes: number;
  cpu_average: number | null;
  cpu_peak: number | null;
  was_paused: boolean;
  exit_code: number | null;
  crash_files: string[];
  removed_files: number;
  chunks: ChunkResult[];
  errors: number;
  warnings: number;
  minecraft: string | null;
  loader: string | null;
  mods: number | null;
  reported_startup_ms: number | null;
  behind_count: number;
  behind_max_ms: number;
  tick_mean_ms: number | null;
  tick_p95_ms: number | null;
  tick_p99_ms: number | null;
  issues: Issue[];
  issues_truncated: boolean;
}

export interface RunOptions {
  chunks: Chunk[];
  radius: number;
  regenerate: boolean;
  watch_minutes: number;
  startup_minutes: number;
  keep_running: boolean;
}

export interface Run {
  uuid: string;
  experiment_uuid: string;
  experiment_name: string;
  name: string;
  status: RunStatus;
  stage: string | null;
  error: string | null;
  options: RunOptions;
  /** Lists leave out the problems and chunks. */
  report: RunReport | null;
  created_by_name: string;
  created: string;
  finished: string | null;
}

export interface ChangeRow {
  location: 'setting' | 'file';
  path: string;
  kind: 'setting' | 'config' | 'mod' | 'datapack' | 'script' | 'other';
  change: Change | null;
  original_change: Change | null;
  matches_original: boolean;
  size: number | null;
  is_text: boolean;
  can_revert: boolean;
}

export interface Comparison {
  compared: string;
  rows: ChangeRow[];
  warnings: string[];
  original_problem: string | null;
}

/** One change to a config that can be applied by itself. Texts are without secrets. */
export interface ApplyPart {
  state: 'ready' | 'done' | 'blocked';
  reason: string | null;
  line: number;
  context_before: string;
  before: string | null;
  after: string | null;
  context_after: string;
  has_secret: boolean;
}

export interface ApplyFile {
  path: string;
  is_new: boolean;
  version: string;
  parts: ApplyPart[];
}

export interface Candidates {
  /** Why nothing can be applied right now. */
  problem: string | null;
  candidates: {
    files: ApplyFile[];
    excluded: { location: 'setting' | 'file'; path: string; change: Change; reason: string }[];
    warnings: string[];
  };
}

export interface Selection {
  path: string;
  version: string;
  parts: number[];
}

export interface AppliedFile {
  path: string;
  is_new: boolean;
  diff: string;
}

export interface Preview {
  files: AppliedFile[];
  token: string;
  server_name: string;
  is_stopped: boolean;
}

export interface Application {
  uuid: string;
  has_server: boolean;
  status: 'applying' | 'applied' | 'failed' | 'undoing' | 'undone' | 'interrupted';
  error: string | null;
  files: AppliedFile[];
  created_by_name: string;
  undone_by_name: string | null;
  created: string;
  undone: string | null;
}

export interface Experiment {
  uuid: string;
  name: string;
  notes: string;
  status: ExperimentStatus;
  stage: 'preparing' | 'copying' | 'restoring' | 'installing' | 'reviewing' | null;
  error: string | null;
  server: { uuid: string; uuid_short: string; state: ServerState | null; suspended: boolean } | null;
  source: { uuid: string | null; name: string };
  node: { uuid: string | null; name: string };
  created_by: string;
  progress: { bytes: number; total: number };
  cancel_requested: boolean;
  open_findings: number;
  verdict: Verdict | null;
  is_expired: boolean;
  created: string;
  approved: string | null;
  expires: string | null;
  ended: string | null;
}

export type CopySource = { type: 'files'; allow_running?: boolean } | { type: 'backup'; uuid: string };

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
  conclusion: string;
  results: TestResult[];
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
    trash: number;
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
  /** The same fields the panel takes for a new server. */
  server: Record<string, unknown>;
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
  changes: { name?: string; notes?: string; expires_in_days?: number; conclusion?: string; verdict?: Verdict | '' },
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

export async function getChanges(uuid: string): Promise<Comparison | null> {
  return (await axiosInstance.get(`${baseUrl}/experiments/${uuid}/changes`)).data.comparison;
}

export async function getDiff(
  uuid: string,
  { location, path }: Pick<ChangeRow, 'location' | 'path'>,
  against: 'copy' | 'original',
): Promise<{ before: string; after: string }> {
  return (await axiosInstance.get(`${baseUrl}/experiments/${uuid}/diff`, { params: { location, path, against } })).data;
}

export async function revertChanges(uuid: string, rows: ChangeRow[]): Promise<void> {
  await axiosInstance.post(`${baseUrl}/experiments/${uuid}/revert`, {
    items: rows.map(({ location, path }) => ({ location, path })),
  });
}

export async function getReport(uuid: string): Promise<string> {
  return (await axiosInstance.get(`${baseUrl}/experiments/${uuid}/report`)).data.report;
}

/** The tests of one experiment, or the latest ones of all experiments. */
export async function getRuns(experiment?: string): Promise<Run[]> {
  return (await axiosInstance.get(experiment ? `${baseUrl}/experiments/${experiment}/runs` : `${baseUrl}/runs`)).data
    .runs;
}

export async function getRun(uuid: string): Promise<Run> {
  return (await axiosInstance.get(`${baseUrl}/runs/${uuid}`)).data.run;
}

export async function getCandidates(uuid: string): Promise<Candidates> {
  return (await axiosInstance.get(`${baseUrl}/experiments/${uuid}/apply`)).data;
}

export async function getPreview(uuid: string, files: Selection[]): Promise<Preview> {
  return (await axiosInstance.post(`${baseUrl}/experiments/${uuid}/apply/preview`, { files })).data;
}

export async function applyChanges(uuid: string, files: Selection[], token: string, name: string): Promise<void> {
  await axiosInstance.post(`${baseUrl}/experiments/${uuid}/apply`, { files, token, name });
}

export async function getApplications(uuid: string): Promise<Application[]> {
  return (await axiosInstance.get(`${baseUrl}/experiments/${uuid}/applications`)).data.applications;
}

export async function undoApplication(uuid: string, overwrite: boolean): Promise<void> {
  await axiosInstance.post(`${baseUrl}/applications/${uuid}/undo`, { overwrite });
}

export async function getRunLog(uuid: string): Promise<string> {
  return (await axiosInstance.get(`${baseUrl}/runs/${uuid}/log`)).data.log;
}

export async function startRun(experiment: string, name: string, options: RunOptions): Promise<void> {
  await axiosInstance.post(`${baseUrl}/experiments/${experiment}/runs`, { name, ...options });
}

export async function cancelRun(uuid: string): Promise<void> {
  await axiosInstance.post(`${baseUrl}/runs/${uuid}/cancel`);
}

export async function deleteRun(uuid: string): Promise<void> {
  await axiosInstance.delete(`${baseUrl}/runs/${uuid}`);
}

export async function addResult(uuid: string, title: string): Promise<void> {
  await axiosInstance.post(`${baseUrl}/experiments/${uuid}/results`, { title, outcome: 'pending' });
}

export async function updateResult(uuid: string, { uuid: result, title, outcome, details }: TestResult): Promise<void> {
  await axiosInstance.patch(`${baseUrl}/experiments/${uuid}/results/${result}`, { title, outcome, details });
}

export async function deleteResult(uuid: string, result: string): Promise<void> {
  await axiosInstance.delete(`${baseUrl}/experiments/${uuid}/results/${result}`);
}

export async function getSettings(): Promise<Settings> {
  return (await axiosInstance.get(`${baseUrl}/settings`)).data.settings;
}

export async function updateSettings(settings: Settings): Promise<Settings> {
  return (await axiosInstance.put(`${baseUrl}/settings`, settings)).data.settings;
}
