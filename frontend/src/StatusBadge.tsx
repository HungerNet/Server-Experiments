import Badge from '@/elements/data-display/Badge.tsx';
import type { Experiment, RunStatus, Verdict } from './api.ts';

function describe(experiment: Experiment): [label: string, color: string] {
  switch (experiment.status) {
    case 'creating':
      return [experiment.cancel_requested ? 'Cancelling' : 'Creating', 'blue'];
    case 'review':
      return ['Needs review', 'yellow'];
    case 'failed':
      return ['Failed', 'red'];
    case 'deleting':
      return ['Deleting', 'orange'];
    case 'deleted':
      return ['Deleted', 'gray'];
  }
  if (experiment.is_expired) return ['Expired', 'orange'];
  if (experiment.server?.suspended) return ['Suspended', 'orange'];

  switch (experiment.server?.state) {
    case 'running':
      return ['Running', 'green'];
    case 'starting':
      return ['Starting', 'yellow'];
    case 'stopping':
      return ['Stopping', 'yellow'];
    case 'offline':
      return ['Offline', 'gray'];
    default:
      return ['Node not answering', 'red'];
  }
}

const verdicts: Record<Verdict, [label: string, color: string]> = {
  success: ['Works', 'green'],
  failure: ['Does not work', 'red'],
  inconclusive: ['Inconclusive', 'gray'],
};

export function VerdictBadge({ verdict }: { verdict: Verdict | null }) {
  if (!verdict) return '-';
  const [label, color] = verdicts[verdict];

  return <Badge color={color}>{label}</Badge>;
}

const runStatuses: Record<RunStatus, [label: string, color: string]> = {
  running: ['Running', 'blue'],
  passed: ['Passed', 'green'],
  failed: ['Failed', 'red'],
  cancelled: ['Cancelled', 'gray'],
};

export function RunBadge({ status }: { status: RunStatus }) {
  const [label, color] = runStatuses[status];

  return (
    <Badge color={color} loading={status === 'running'}>
      {label}
    </Badge>
  );
}

export default function StatusBadge({ experiment }: { experiment: Experiment }) {
  const [label, color] = describe(experiment);

  return (
    <Badge color={color} loading={experiment.status === 'creating' || experiment.status === 'deleting'}>
      {label}
    </Badge>
  );
}
