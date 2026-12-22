import { faTriangleExclamation } from '@fortawesome/free-solid-svg-icons';
import { useQueryClient } from '@tanstack/react-query';
import { useState } from 'react';
import { useNavigate, useSearchParams } from 'react-router';
import type { AdminServer } from '@/lib/schemas/admin/servers.ts';
import getServers from '@/api/admin/servers/getServers.ts';
import { httpErrorToHuman } from '@/api/axios.ts';
import Button from '@/elements/buttons/Button.tsx';
import AdminContentContainer from '@/elements/containers/AdminContentContainer.tsx';
import Table, { TableData, TableRow } from '@/elements/data-display/Table.tsx';
import TitleCard from '@/elements/data-display/TitleCard.tsx';
import Alert from '@/elements/feedback/Alert.tsx';
import Checkbox from '@/elements/input/Checkbox.tsx';
import NumberInput from '@/elements/input/NumberInput.tsx';
import Select from '@/elements/input/Select.tsx';
import ServerSelect from '@/elements/input/ServerSelect.tsx';
import SizeInput from '@/elements/input/SizeInput.tsx';
import TextArea from '@/elements/input/TextArea.tsx';
import TextInput from '@/elements/input/TextInput.tsx';
import Group from '@/elements/layout/Group.tsx';
import SegmentedControl from '@/elements/layout/SegmentedControl.tsx';
import Stack from '@/elements/layout/Stack.tsx';
import ResourceView from '@/elements/ResourceView.tsx';
import Text from '@/elements/typography/Text.tsx';
import { bytesToString } from '@/lib/format/size.ts';
import { formatDateTime } from '@/lib/format/time.ts';
import { queryKeys } from '@/lib/queryKeys.ts';
import { usePollingResource } from '@/plugins/resource/usePollingResource.ts';
import { useToast } from '@/providers/ToastProvider.tsx';
import { createExperiment, experimentsKey, getSource, type SourceDetails, type SourceEntry } from './api.ts';

const MIB = 1024 * 1024;

type Selection = 'copy' | 'fresh' | 'skip';

/** Generated content that a test does not need. */
const skippedByDefault = ['logs', 'crash-reports', 'debug', 'backups', 'simplebackups', '.cache'];

function selectByDefault(entry: SourceEntry): Selection {
  return skippedByDefault.includes(entry.name.toLowerCase()) ? 'skip' : 'copy';
}

function CreateForm({ details }: { details: SourceDetails }) {
  const { source, nodes, settings } = details;
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const { addToast } = useToast();

  const canCopyFiles = source.state === 'offline';
  const usableNodes = nodes.filter((node) => !node.maintenance && node.free_allocations >= source.allocations);
  const defaultNode = usableNodes.find((node) => node.uuid !== source.node_uuid) ?? usableNodes[0];

  const [name, setName] = useState(`${source.name} experiment`.slice(0, 100));
  const [notes, setNotes] = useState('');
  const [method, setMethod] = useState<'files' | 'backup'>(canCopyFiles ? 'files' : 'backup');
  const [backupUuid, setBackupUuid] = useState<string | null>(null);
  const [selection, setSelection] = useState<Record<string, Selection>>(() =>
    Object.fromEntries(source.entries.map((entry) => [entry.name, selectByDefault(entry)])),
  );
  const [nodeUuid, setNodeUuid] = useState<string | null>(defaultNode?.uuid ?? null);
  const [memory, setMemory] = useState(source.limits.memory || 4096);
  const [cpu, setCpu] = useState(source.limits.cpu || 200);
  const [disk, setDisk] = useState(Math.max(source.limits.disk, Math.ceil((source.size * 1.25) / MIB), 1024));
  const [days, setDays] = useState(settings.default_expiry_days);
  const [ignoreDiskSpace, setIgnoreDiskSpace] = useState(false);
  const [saving, setSaving] = useState(false);

  const backup = method === 'backup' ? source.backups.find((backup) => backup.uuid === backupUuid) : undefined;
  const node = nodes.find((node) => node.uuid === nodeUuid);
  const isBackupElsewhere = !!backup && !backup.shared && backup.node_uuid !== nodeUuid;

  const leftOut = source.entries
    .filter((entry) => selection[entry.name] !== 'copy')
    .reduce((total, entry) => total + (entry.size ?? 0), 0);
  const kept = source.size - leftOut;
  // A backup can only be restored whole, so it needs the full space for a moment.
  const required = method === 'backup' ? source.size : kept;
  const free = node?.disk ? node.disk.total - node.disk.used : 0;
  const reserve = node?.disk ? (node.disk.total * settings.disk_reserve_percent) / 100 : 0;
  const isSpaceShort = !!node?.disk && free < required + reserve;
  const isDiskLimitShort = disk * MIB < required;
  const needsSpaceCheck = isSpaceShort || !source.is_measured;

  const canCreate =
    !source.problem &&
    !!name.trim() &&
    !!node?.disk &&
    (method === 'files' ? canCopyFiles : !!backup && !isBackupElsewhere) &&
    memory > 0 &&
    cpu > 0 &&
    !isDiskLimitShort &&
    (!needsSpaceCheck || ignoreDiskSpace);

  // Nodes only list folders that hold at least 1% of the server.
  const describeSize = (size: number | null) => {
    if (size !== null) return bytesToString(size);
    return source.is_measured ? `Under ${bytesToString(Math.ceil(source.size / 100))}` : 'Unknown';
  };

  const pick = (wanted: Selection) =>
    source.entries.filter((entry) => selection[entry.name] === wanted).map((entry) => entry.name);

  const create = () => {
    if (!node) return;

    setSaving(true);
    createExperiment({
      source_server: source.uuid,
      name: name.trim(),
      notes,
      node_uuid: node.uuid,
      source: backup ? { type: 'backup', uuid: backup.uuid } : { type: 'files' },
      skip: pick('skip'),
      fresh_worlds: pick('fresh'),
      limits: { memory, cpu, disk },
      expires_in_days: days,
      ignore_disk_space: needsSpaceCheck && ignoreDiskSpace,
    })
      .then((experiment) => {
        queryClient.invalidateQueries({ queryKey: experimentsKey });
        navigate(`/admin/experiments/${experiment.uuid}`);
      })
      .catch((error) => {
        addToast(httpErrorToHuman(error), 'error');
        setSaving(false);
      });
  };

  if (source.problem) {
    return (
      <Alert color='red' icon={faTriangleExclamation} title='This server cannot be copied'>
        {source.problem}
      </Alert>
    );
  }

  return (
    <>
      <TitleCard title='What to copy'>
        <Stack>
          <SegmentedControl
            value={method}
            onChange={(value) => setMethod(value as 'files' | 'backup')}
            data={[
              { value: 'files', label: 'Current files' },
              { value: 'backup', label: 'A backup' },
            ]}
          />
          {method === 'files' && !canCopyFiles && (
            <Alert color='yellow' icon={faTriangleExclamation} title='The original server is running'>
              Copying a running world can corrupt the copy. Stop the server yourself first, or use one of its backups,
              which does not interrupt anyone.
            </Alert>
          )}
          {method === 'backup' && (
            <Select
              label='Backup'
              withAsterisk
              placeholder={source.backups.length ? 'Choose a backup' : 'This server has no finished backups'}
              disabled={!source.backups.length}
              value={backupUuid}
              onChange={setBackupUuid}
              data={source.backups.map((backup) => ({
                value: backup.uuid,
                label: `${backup.name} (${formatDateTime(backup.created)}, ${bytesToString(backup.bytes)})`,
              }))}
            />
          )}

          <Table columns={[{ name: 'Name' }, { name: 'Size' }, { name: 'In the experiment' }]}>
            {source.entries.map((entry) => (
              <TableRow key={entry.name}>
                <TableData>
                  {entry.name}
                  {entry.directory && '/'}
                </TableData>
                <TableData>{describeSize(entry.size)}</TableData>
                <TableData>
                  <SegmentedControl
                    size='xs'
                    aria-label={`What to do with ${entry.name}`}
                    value={selection[entry.name]}
                    onChange={(value) => setSelection((current) => ({ ...current, [entry.name]: value as Selection }))}
                    data={[
                      { value: 'copy', label: 'Copy' },
                      ...(entry.world ? [{ value: 'fresh', label: 'Same seed, new chunks' }] : []),
                      { value: 'skip', label: 'Leave out' },
                    ]}
                  />
                </TableData>
              </TableRow>
            ))}
          </Table>
          <Text size='sm' c='dimmed'>
            The experiment starts with about {bytesToString(kept)} of files. Databases, schedules, mounts, and subusers
            are never copied.
          </Text>
        </Stack>
      </TitleCard>

      <TitleCard title='Where it runs'>
        <Stack>
          <Select
            label='Node'
            withAsterisk
            value={nodeUuid}
            onChange={setNodeUuid}
            data={nodes.map((node) => ({
              value: node.uuid,
              label: `${node.name}${node.uuid === source.node_uuid ? ' (runs the original)' : ''}`,
              disabled: node.maintenance || node.free_allocations < source.allocations,
            }))}
          />
          {!usableNodes.length && (
            <Alert color='red' icon={faTriangleExclamation}>
              No node has {source.allocations} free allocations on one IP address.
            </Alert>
          )}
          {node && !node.disk && (
            <Alert color='red' icon={faTriangleExclamation}>
              This node is not answering.
            </Alert>
          )}
          {node?.uuid === source.node_uuid && (
            <Alert color='yellow' icon={faTriangleExclamation} title='Shares a machine with the original'>
              The experiment gets its own files, ports, and limits, but both servers share the CPU, disk, and network of
              this node. Another node keeps them further apart.
            </Alert>
          )}
          {isBackupElsewhere && (
            <Alert color='red' icon={faTriangleExclamation}>
              This backup is stored on {nodes.find((node) => node.uuid === backup?.node_uuid)?.name ?? 'another node'},
              so it can only be restored there.
            </Alert>
          )}
          <Group grow align='start'>
            <SizeInput label='Memory' withAsterisk mode='mb' min={1} value={memory} onChange={setMemory} />
            <NumberInput
              label='CPU'
              withAsterisk
              min={1}
              suffix='%'
              value={cpu}
              onChange={(value) => setCpu(Number(value) || 0)}
            />
            <SizeInput label='Disk' withAsterisk mode='mb' min={1} value={disk} onChange={setDisk} />
          </Group>
          {isDiskLimitShort && (
            <Alert color='red' icon={faTriangleExclamation}>
              The copy needs about {bytesToString(required)}, which is more than this disk limit.
            </Alert>
          )}
          {node?.disk && (
            <Text size='sm' c='dimmed'>
              {node.name} reports {bytesToString(free)} of free disk space. The copy needs about{' '}
              {bytesToString(required)}, and {bytesToString(reserve)} have to stay free.
            </Text>
          )}
          {needsSpaceCheck && (
            <Alert
              color='red'
              icon={faTriangleExclamation}
              title={isSpaceShort ? 'Not enough disk space' : 'Size not known yet'}
            >
              <Stack>
                {isSpaceShort
                  ? 'A full disk can stop every server on this node. Nodes only report the space of their main disk, so this can be wrong if servers are stored on another one.'
                  : 'The original’s node has not measured all of its files yet, so the copy can be much larger than shown. This page updates by itself, usually within three minutes.'}
                <Checkbox
                  label='I checked that the disk that stores servers has enough space'
                  checked={ignoreDiskSpace}
                  onChange={(event) => setIgnoreDiskSpace(event.currentTarget.checked)}
                />
              </Stack>
            </Alert>
          )}
        </Stack>
      </TitleCard>

      <TitleCard title='Details'>
        <Stack>
          <TextInput
            label='Name'
            withAsterisk
            maxLength={100}
            value={name}
            onChange={(event) => setName(event.currentTarget.value)}
          />
          <TextArea
            label='Notes'
            description='What you want to find out, so that others know what this is for.'
            autosize
            minRows={2}
            value={notes}
            onChange={(event) => setNotes(event.currentTarget.value)}
          />
          <NumberInput
            label='Expires after (days)'
            description='The experiment is stopped then, but only deleted when you confirm it. 0 means never.'
            min={0}
            max={365}
            value={days}
            onChange={(value) => setDays(Number(value) || 0)}
          />
        </Stack>
      </TitleCard>

      <Group>
        <Button onClick={create} disabled={!canCreate} loading={saving}>
          Create experiment
        </Button>
        <Text size='sm' c='dimmed'>
          It stays locked until you have reviewed its configs.
        </Text>
      </Group>
    </>
  );
}

export default function CreateExperiment() {
  const [params, setParams] = useSearchParams();
  const serverUuid = params.get('server');
  const resource = usePollingResource({
    queryKey: [...experimentsKey, 'source', serverUuid],
    queryFn: () => getSource(serverUuid!),
    enabled: !!serverUuid,
    interval: 10_000,
    retryOnError: 5,
  });
  const source = resource.data?.source;

  return (
    <AdminContentContainer title='Create experiment'>
      <Stack>
        <TitleCard title='Original server'>
          <ServerSelect<AdminServer>
            label='Server'
            withAsterisk
            value={serverUuid}
            selectedItem={source ? ({ uuid: source.uuid, name: source.name } as AdminServer) : undefined}
            onChange={(uuid) => setParams(uuid ? { server: uuid } : {}, { replace: true })}
            queryKey={queryKeys.admin.servers.all()}
            paginatedFetcher={(page, search) => getServers(page, search)}
          />
        </TitleCard>
        {serverUuid && (
          <ResourceView resource={resource}>
            {(details) => <CreateForm key={details.source.uuid} details={details} />}
          </ResourceView>
        )}
      </Stack>
    </AdminContentContainer>
  );
}
