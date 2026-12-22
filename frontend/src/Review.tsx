import { faCheck, faLock, faRotate, faTriangleExclamation } from '@fortawesome/free-solid-svg-icons';
import { FontAwesomeIcon } from '@fortawesome/react-fontawesome';
import { useState } from 'react';
import Button from '@/elements/buttons/Button.tsx';
import Badge from '@/elements/data-display/Badge.tsx';
import { TableData, TableRow, TableSelectionCell, tableSelectionHeader } from '@/elements/data-display/Table.tsx';
import Alert from '@/elements/feedback/Alert.tsx';
import Group from '@/elements/layout/Group.tsx';
import Stack from '@/elements/layout/Stack.tsx';
import ConfirmationModal from '@/elements/modals/ConfirmationModal.tsx';
import Code from '@/elements/typography/Code.tsx';
import Text from '@/elements/typography/Text.tsx';
import {
  approveExperiment,
  type ExperimentDetails,
  type Finding,
  type FindingKind,
  rescanExperiment,
  resolveFindings,
} from './api.ts';
import { useAction } from './ExperimentView.tsx';
import ListTable from './ListTable.tsx';

const kinds: Record<FindingKind, { name: string; risk: string }> = {
  discord_webhook: { name: 'Discord webhook', risk: 'Would post to your real channel' },
  discord_token: { name: 'Discord bot token', risk: 'Would log in as your real bot' },
  database: { name: 'Database', risk: 'Could change production data' },
  secret: { name: 'Password or key', risk: 'Could reach a production service' },
  endpoint: { name: 'Remote address', risk: 'Could connect to a production service' },
  port: { name: 'Port', risk: 'Belongs to the original server' },
  offline_mode: { name: 'Offline mode', risk: 'Lets anyone join under any name without a proxy' },
  rcon: { name: 'RCON', risk: 'Opens a remote console' },
};

const states: Record<Finding['state'], { name: string; color: string }> = {
  open: { name: 'Open', color: 'yellow' },
  fixed: { name: 'Changed', color: 'green' },
  kept: { name: 'Kept', color: 'gray' },
};

export default function Review({ experiment }: { experiment: ExperimentDetails }) {
  const { run, running } = useAction();
  const [selected, setSelected] = useState<string[]>([]);
  const [isApproving, setIsApproving] = useState(false);

  const canResolve = experiment.status === 'review' || experiment.status === 'ready';
  const selectable = experiment.findings.filter((finding) => finding.state !== 'fixed');
  const chosen = selectable.filter((finding) => selected.includes(finding.id));
  const open = experiment.findings.filter((finding) => finding.state === 'open');

  const resolve = async (action: 'fix' | 'keep' | 'reopen', findings: Finding[]) => {
    const ids = findings.map((finding) => finding.id);
    if (await run(action, () => resolveFindings(experiment.uuid, action, ids))) setSelected([]);
  };
  const approve = async (acceptOpen: boolean) => {
    if (await run('approve', () => approveExperiment(experiment.uuid, acceptOpen), 'The experiment can be started.')) {
      setIsApproving(false);
    }
  };

  return (
    <Stack>
      <ConfirmationModal
        opened={isApproving}
        onClose={() => setIsApproving(false)}
        title='Unlock with open findings'
        confirm='Unlock anyway'
        onConfirmed={() => approve(true)}
      >
        {open.length} value(s) still look like they belong to production. Starting the experiment could affect your live
        server, its database, or its Discord bot.
      </ConfirmationModal>

      {experiment.status === 'review' && (
        <Alert color='yellow' icon={faLock} title='Locked until you approve it'>
          <Stack>
            These values were copied from {experiment.source.name}. Change the ones that could reach production, then
            unlock the experiment. The check cannot recognize everything, so also think about what your mods connect to.
            <Group>
              <Button
                color='green'
                leftSection={<FontAwesomeIcon icon={faCheck} />}
                loading={running === 'approve'}
                onClick={() => (open.length ? setIsApproving(true) : approve(false))}
              >
                Unlock experiment
              </Button>
            </Group>
          </Stack>
        </Alert>
      )}
      {experiment.warnings.length > 0 && (
        <Alert color='orange' icon={faTriangleExclamation} title='Good to know'>
          <ul className='list-disc pl-4'>
            {experiment.warnings.map((warning) => (
              <li key={warning}>{warning}</li>
            ))}
          </ul>
        </Alert>
      )}

      {canResolve && (
        <Group>
          <Button
            disabled={!open.length}
            loading={running === 'fix' && !chosen.length}
            onClick={() => resolve('fix', open)}
          >
            Change all open values
          </Button>
          <Button variant='default' disabled={!chosen.length} onClick={() => resolve('fix', chosen)}>
            Change selected
          </Button>
          <Button variant='default' disabled={!chosen.length} onClick={() => resolve('keep', chosen)}>
            Keep selected
          </Button>
          <Button
            variant='default'
            disabled={!chosen.some((finding) => finding.state === 'kept')}
            onClick={() => resolve('reopen', chosen)}
          >
            Reopen selected
          </Button>
          <Button
            variant='default'
            leftSection={<FontAwesomeIcon icon={faRotate} />}
            loading={running === 'rescan'}
            onClick={() => void run('rescan', () => rescanExperiment(experiment.uuid), 'Scan finished.')}
          >
            Scan again
          </Button>
        </Group>
      )}

      <ListTable
        columns={[
          tableSelectionHeader({
            checked: selectable.length > 0 && chosen.length === selectable.length,
            indeterminate: chosen.length > 0 && chosen.length < selectable.length,
            onChange: (checked) => setSelected(checked ? selectable.map((finding) => finding.id) : []),
          }),
          { name: 'Status' },
          { name: 'Setting' },
          { name: 'Found' },
          { name: 'Value' },
        ]}
        empty={<Text c='dimmed'>Nothing in the configs looks like it belongs to production.</Text>}
      >
        {experiment.findings.map((finding) => (
          <TableRow key={finding.id}>
            <TableSelectionCell
              id={finding.id}
              checked={selected.includes(finding.id)}
              disabled={!canResolve || finding.state === 'fixed'}
              onChange={(checked) =>
                setSelected((current) =>
                  checked ? [...current, finding.id] : current.filter((selectedId) => selectedId !== finding.id),
                )
              }
            />
            <TableData>
              <Badge color={states[finding.state].color}>{states[finding.state].name}</Badge>
            </TableData>
            <TableData>
              <Code>{finding.key || '-'}</Code>
              <Text size='xs' c='dimmed'>
                {finding.location === 'variable' ? 'Startup variable' : `${finding.target}, line ${finding.line}`}
              </Text>
            </TableData>
            <TableData>
              {kinds[finding.kind].name}
              <Text size='xs' c='dimmed'>
                {kinds[finding.kind].risk}
              </Text>
            </TableData>
            <TableData>
              {finding.preview}
              <Text size='xs' c='dimmed'>
                {finding.state === 'fixed' ? 'Changed to' : 'Change to'} {finding.suggestion || 'nothing (empty)'}
              </Text>
            </TableData>
          </TableRow>
        ))}
      </ListTable>
    </Stack>
  );
}
