import {
  faArrowUpRightFromSquare,
  faCircleInfo,
  faClipboardCheck,
  faCodeCompare,
  faFileImport,
  faMagnifyingGlass,
  faTrash,
  faTriangleExclamation,
  faVial,
} from '@fortawesome/free-solid-svg-icons';
import { FontAwesomeIcon } from '@fortawesome/react-fontawesome';
import { useQueryClient } from '@tanstack/react-query';
import { type ReactNode, useState } from 'react';
import { useNavigate, useParams } from 'react-router';
import { httpErrorToHuman } from '@/api/axios.ts';
import Button from '@/elements/buttons/Button.tsx';
import AdminContentContainer from '@/elements/containers/AdminContentContainer.tsx';
import TableLink from '@/elements/data-display/TableLink.tsx';
import TitleCard from '@/elements/data-display/TitleCard.tsx';
import Alert from '@/elements/feedback/Alert.tsx';
import Progress from '@/elements/feedback/Progress.tsx';
import Checkbox from '@/elements/input/Checkbox.tsx';
import NumberInput from '@/elements/input/NumberInput.tsx';
import TextArea from '@/elements/input/TextArea.tsx';
import TextInput from '@/elements/input/TextInput.tsx';
import Group from '@/elements/layout/Group.tsx';
import Stack from '@/elements/layout/Stack.tsx';
import ConfirmationModal from '@/elements/modals/ConfirmationModal.tsx';
import SubNavigation from '@/elements/navigation/SubNavigation.tsx';
import ResourceView from '@/elements/ResourceView.tsx';
import FormattedTimestamp from '@/elements/time/FormattedTimestamp.tsx';
import Text from '@/elements/typography/Text.tsx';
import { bytesToString, mbToBytes } from '@/lib/format/size.ts';
import { usePollingResource } from '@/plugins/resource/usePollingResource.ts';
import { useToast } from '@/providers/ToastProvider.tsx';
import {
  cancelExperiment,
  deleteExperiment,
  type ExperimentDetails,
  experimentsKey,
  getExperiment,
  type PowerAction,
  sendPower,
  updateExperiment,
} from './api.ts';
import Apply from './Apply.tsx';
import Changes from './Changes.tsx';
import Results from './Results.tsx';
import Review from './Review.tsx';
import StatusBadge from './StatusBadge.tsx';
import Tests from './Tests.tsx';

const stages = {
  preparing: 'Creating the server',
  copying: 'Copying files',
  installing: 'Running the install script',
  restoring: 'Restoring the backup',
  reviewing: 'Checking the configs',
};

/** Runs an action, reports its error, and refreshes everything about experiments afterwards. */
export function useAction() {
  const queryClient = useQueryClient();
  const { addToast } = useToast();
  const [running, setRunning] = useState<string | null>(null);

  const run = async (name: string, action: () => Promise<void>, success?: string): Promise<boolean> => {
    setRunning(name);
    try {
      await action();
      if (success) addToast(success, 'success');
      return true;
    } catch (error) {
      addToast(httpErrorToHuman(error), 'error');
      return false;
    } finally {
      await queryClient.invalidateQueries({ queryKey: experimentsKey });
      setRunning(null);
    }
  };

  return { run, running };
}

function Row({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className='flex flex-wrap justify-between gap-x-4 gap-y-1'>
      <Text c='dimmed'>{label}</Text>
      <Text component='div' className='text-right break-words min-w-0'>
        {children}
      </Text>
    </div>
  );
}

function PowerButtons({ experiment }: { experiment: ExperimentDetails }) {
  const { run, running } = useAction();
  const state = experiment.server?.state;
  const isUsable = experiment.status === 'ready' && !experiment.is_expired && !experiment.server?.suspended;

  const button = (action: PowerAction, label: string, color: string, enabled: boolean) => (
    <Button
      key={action}
      color={color}
      disabled={!enabled}
      loading={running === action}
      onClick={() => void run(action, () => sendPower(experiment.uuid, action))}
    >
      {label}
    </Button>
  );

  return (
    <Group gap='xs'>
      {button('start', 'Start', 'green', isUsable && state === 'offline')}
      {button('restart', 'Restart', 'gray', isUsable && state === 'running')}
      {state === 'stopping'
        ? button('kill', 'Kill', 'red', true)
        : button('stop', 'Stop', 'red', state === 'running' || state === 'starting')}
    </Group>
  );
}

function DeleteModal({
  experiment,
  opened,
  onClose,
}: {
  experiment: ExperimentDetails;
  opened: boolean;
  onClose: () => void;
}) {
  const navigate = useNavigate();
  const { run } = useAction();
  const [name, setName] = useState('');
  const [force, setForce] = useState(false);
  const isHistory = experiment.status === 'deleted';

  const close = () => {
    setName('');
    setForce(false);
    onClose();
  };
  const confirm = async () => {
    if (await run('delete', () => deleteExperiment(experiment.uuid, name, force), 'Deleted.')) {
      close();
      navigate('/admin/experiments');
    }
  };

  return (
    <ConfirmationModal
      opened={opened}
      onClose={close}
      title={isHistory ? 'Remove from history' : 'Delete experiment'}
      confirm={isHistory ? 'Remove' : 'Delete'}
      onConfirmed={confirm}
    >
      {isHistory ? (
        'This removes the notes, results, and list of changes of this experiment, its test runs with their logs, and the backups of configs it changed on the original. Those changes stay, but can no longer be undone here.'
      ) : (
        <Stack>
          <Text>
            This permanently deletes the experiment&apos;s server, files, and backups. {experiment.source.name} is not
            affected.
          </Text>
          <TextInput
            label={`Enter "${experiment.name}" to confirm`}
            value={name}
            onChange={(event) => setName(event.currentTarget.value)}
          />
          <Checkbox
            label='Delete it even if its node does not answer'
            description='The files stay on that node, so remove them there yourself.'
            checked={force}
            onChange={(event) => setForce(event.currentTarget.checked)}
          />
        </Stack>
      )}
    </ConfirmationModal>
  );
}

function CreationProgress({ experiment }: { experiment: ExperimentDetails }) {
  const { run, running } = useAction();
  const { bytes, total } = experiment.progress;
  // The total comes from the node's last measurement, so a copy can turn out larger.
  const hasProgress = experiment.stage === 'copying' && total > 0 && bytes <= total;

  return (
    <TitleCard title={experiment.stage ? stages[experiment.stage] : 'Creating'}>
      <Stack>
        <Progress indeterminate={!hasProgress} value={hasProgress ? (bytes / total) * 100 : 0} />
        {hasProgress && (
          <Text size='sm' c='dimmed'>
            {bytesToString(bytes)} of {bytesToString(total)}
          </Text>
        )}
        <Group>
          <Button
            color='red'
            variant='default'
            disabled={experiment.cancel_requested}
            loading={running === 'cancel'}
            onClick={() => void run('cancel', () => cancelExperiment(experiment.uuid))}
          >
            {experiment.cancel_requested ? 'Cancelling' : 'Cancel'}
          </Button>
          {experiment.stage === 'restoring' && (
            <Text size='sm' c='dimmed'>
              A restore cannot be interrupted, so cancelling takes effect once it is done.
            </Text>
          )}
        </Group>
      </Stack>
    </TitleCard>
  );
}

function Overview({ experiment }: { experiment: ExperimentDetails }) {
  const navigate = useNavigate();
  const { run, running } = useAction();
  const [notes, setNotes] = useState(experiment.notes);
  const [days, setDays] = useState(7);
  const { plan, server } = experiment;
  const isGone = experiment.status === 'deleted';

  return (
    <Stack>
      {experiment.status === 'creating' && <CreationProgress experiment={experiment} />}
      {experiment.error && (
        <Alert color='red' icon={faTriangleExclamation} title='Something went wrong'>
          {experiment.error}
        </Alert>
      )}
      {experiment.is_expired && !isGone && (
        <Alert color='orange' icon={faTriangleExclamation} title='This experiment expired'>
          It is being stopped and stays locked, and its files still use disk space. Extend it below or delete it.
        </Alert>
      )}

      <div className='grid grid-cols-1 lg:grid-cols-2 gap-4'>
        <TitleCard title='Experiment'>
          <Stack gap='xs'>
            <Row label='Original server'>
              {experiment.source.uuid ? (
                <TableLink to={`/admin/servers/${experiment.source.uuid}`}>{experiment.source.name}</TableLink>
              ) : (
                `${experiment.source.name} (deleted)`
              )}
            </Row>
            <Row label='Copied from'>
              {plan.source.type === 'backup'
                ? 'A backup'
                : plan.source.allow_running
                  ? 'Its files, while it was running'
                  : 'Its files'}
            </Row>
            <Row label='Node'>{experiment.node.name}</Row>
            <Row label='Limits'>
              {plan.limits.memory ? bytesToString(mbToBytes(plan.limits.memory)) : 'Unlimited'} memory,{' '}
              {plan.limits.cpu ? `${plan.limits.cpu}%` : 'unlimited'} CPU,{' '}
              {plan.limits.disk ? bytesToString(mbToBytes(plan.limits.disk)) : 'unlimited'} disk
            </Row>
            {experiment.ports.length > 0 && (
              <Row label='Ports'>{experiment.ports.map((port) => `${port.from} → ${port.to}`).join(', ')}</Row>
            )}
            {plan.fresh_worlds.length > 0 && <Row label='New chunks'>{plan.fresh_worlds.join(', ')}</Row>}
            {plan.skip.length > 0 && <Row label='Left out'>{plan.skip.join(', ')}</Row>}
            <Row label='Created'>
              <FormattedTimestamp timestamp={experiment.created} /> by {experiment.created_by}
            </Row>
            {isGone && (
              <Row label='Deleted'>
                <FormattedTimestamp timestamp={experiment.ended} />
              </Row>
            )}
          </Stack>
          {server && (
            <Group mt='md'>
              <Button
                onClick={() => navigate(`/server/${server.uuid_short}`)}
                variant='default'
                leftSection={<FontAwesomeIcon icon={faArrowUpRightFromSquare} />}
              >
                Open server
              </Button>
              <Button onClick={() => navigate(`/admin/servers/${server.uuid}`)} variant='default'>
                Server settings
              </Button>
            </Group>
          )}
        </TitleCard>

        <Stack>
          {!isGone && (
            <TitleCard title='Expiry'>
              <Stack>
                <Text>
                  {experiment.expires ? (
                    <>
                      Stops <FormattedTimestamp timestamp={experiment.expires} />.
                    </>
                  ) : (
                    'Does not expire.'
                  )}
                </Text>
                <Group align='end'>
                  <NumberInput
                    label='Keep for (days from now, 0 for no expiry)'
                    min={0}
                    max={365}
                    value={days}
                    onChange={(value) => setDays(Number(value) || 0)}
                  />
                  <Button
                    loading={running === 'expiry'}
                    onClick={() =>
                      void run('expiry', () => updateExperiment(experiment.uuid, { expires_in_days: days }), 'Updated.')
                    }
                  >
                    Update
                  </Button>
                </Group>
              </Stack>
            </TitleCard>
          )}
          <TitleCard title='Notes'>
            <Stack>
              <TextArea
                aria-label='Notes'
                autosize
                minRows={4}
                value={notes}
                onChange={(event) => setNotes(event.currentTarget.value)}
              />
              <Group>
                <Button
                  disabled={notes === experiment.notes}
                  loading={running === 'notes'}
                  onClick={() => void run('notes', () => updateExperiment(experiment.uuid, { notes }), 'Notes saved.')}
                >
                  Save notes
                </Button>
              </Group>
            </Stack>
          </TitleCard>
        </Stack>
      </div>
    </Stack>
  );
}

export default function ExperimentView() {
  const { id } = useParams<'id'>();
  const [isDeleting, setIsDeleting] = useState(false);
  const resource = usePollingResource({
    queryKey: [...experimentsKey, 'detail', id],
    queryFn: () => getExperiment(id!),
    interval: 3000,
    retryOnError: 5,
    stopWhen: (experiment) => experiment.status === 'deleted',
  });

  return (
    <ResourceView resource={resource}>
      {(experiment) => (
        <AdminContentContainer
          title={experiment.name}
          contentRight={
            <Group>
              <StatusBadge experiment={experiment} />
              {experiment.status === 'ready' && <PowerButtons experiment={experiment} />}
              {experiment.status !== 'creating' && experiment.status !== 'deleting' && (
                <Button
                  color='red'
                  variant='outline'
                  leftSection={<FontAwesomeIcon icon={faTrash} />}
                  onClick={() => setIsDeleting(true)}
                >
                  {experiment.status === 'deleted' ? 'Remove' : 'Delete'}
                </Button>
              )}
            </Group>
          }
        >
          <DeleteModal experiment={experiment} opened={isDeleting} onClose={() => setIsDeleting(false)} />
          <SubNavigation
            baseUrl={`/admin/experiments/${experiment.uuid}`}
            items={[
              {
                name: 'Overview',
                icon: faCircleInfo,
                path: '/',
                element: <Overview key={experiment.uuid} experiment={experiment} />,
              },
              {
                name: experiment.open_findings ? `Review (${experiment.open_findings})` : 'Review',
                icon: faMagnifyingGlass,
                path: '/review',
                element: <Review experiment={experiment} />,
                hidden: experiment.status === 'creating' || experiment.status === 'failed',
              },
              {
                name: 'Changes',
                icon: faCodeCompare,
                path: '/changes',
                element: <Changes experiment={experiment} />,
                hidden: ['creating', 'failed', 'deleting'].includes(experiment.status),
              },
              {
                name: 'Test runs',
                icon: faVial,
                path: '/tests',
                element: <Tests key={experiment.uuid} experiment={experiment} />,
                hidden: ['creating', 'review', 'failed'].includes(experiment.status),
              },
              {
                name: 'Results',
                icon: faClipboardCheck,
                path: '/results',
                element: <Results key={experiment.uuid} experiment={experiment} />,
              },
              {
                name: 'Apply',
                icon: faFileImport,
                path: '/apply',
                element: <Apply key={experiment.uuid} experiment={experiment} />,
                hidden: !['ready', 'deleted'].includes(experiment.status),
              },
            ]}
          />
        </AdminContentContainer>
      )}
    </ResourceView>
  );
}
