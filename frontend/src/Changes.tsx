import { faCodeCompare, faFileExport, faRotate, faTriangleExclamation } from '@fortawesome/free-solid-svg-icons';
import { FontAwesomeIcon } from '@fortawesome/react-fontawesome';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useState } from 'react';
import { httpErrorToHuman } from '@/api/axios.ts';
import Button from '@/elements/buttons/Button.tsx';
import Badge from '@/elements/data-display/Badge.tsx';
import { TableData, TableRow, TableSelectionCell, tableSelectionHeader } from '@/elements/data-display/Table.tsx';
import { MonacoDiffEditor } from '@/elements/editors/MonacoEditor.tsx';
import Alert from '@/elements/feedback/Alert.tsx';
import Spinner from '@/elements/feedback/Spinner.tsx';
import TextInput from '@/elements/input/TextInput.tsx';
import Group from '@/elements/layout/Group.tsx';
import SegmentedControl from '@/elements/layout/SegmentedControl.tsx';
import Stack from '@/elements/layout/Stack.tsx';
import ConfirmationModal from '@/elements/modals/ConfirmationModal.tsx';
import { Modal } from '@/elements/modals/Modal.tsx';
import FormattedTimestamp from '@/elements/time/FormattedTimestamp.tsx';
import Code from '@/elements/typography/Code.tsx';
import Text from '@/elements/typography/Text.tsx';
import { downloadTextFile } from '@/lib/download/download.ts';
import { bytesToString } from '@/lib/format/size.ts';
import {
  type Change,
  type ChangeRow,
  changesKey,
  type ExperimentDetails,
  getChanges,
  getDiff,
  getReport,
  revertChanges,
} from './api.ts';
import { useAction } from './ExperimentView.tsx';
import ListTable from './ListTable.tsx';

type Against = 'copy' | 'original';

/** Rendering thousands of rows makes the page slow, and nobody reads that far without searching. */
const maxRows = 200;

const changeBadges: Record<Change, { name: string; color: string }> = {
  added: { name: 'Added', color: 'green' },
  changed: { name: 'Changed', color: 'blue' },
  removed: { name: 'Removed', color: 'red' },
};

const kinds: Record<ChangeRow['kind'], string> = {
  setting: 'Startup setting',
  config: 'Config',
  mod: 'Mod or plugin',
  datapack: 'Datapack',
  script: 'Script',
  other: 'File',
};

const rowId = (row: ChangeRow) => `${row.location}:${row.path}`;

function ChangeBadge({ change }: { change: Change | null }) {
  if (!change) return <Text c='dimmed'>Same</Text>;

  return <Badge color={changeBadges[change].color}>{changeBadges[change].name}</Badge>;
}

function DiffModal({
  experiment,
  row,
  onClose,
}: {
  experiment: ExperimentDetails;
  row: ChangeRow | null;
  onClose: () => void;
}) {
  const [against, setAgainst] = useState<Against>('copy');
  const { data, error } = useQuery({
    queryKey: [...changesKey, experiment.uuid, 'diff', row && rowId(row), against],
    queryFn: () => getDiff(experiment.uuid, row!, against),
    enabled: !!row,
    gcTime: 0,
  });

  return (
    <Modal opened={!!row} onClose={onClose} title={row?.path} size='90%'>
      <Stack>
        <Group justify='space-between'>
          <SegmentedControl
            value={against}
            onChange={(value) => setAgainst(value as Against)}
            data={[
              { value: 'copy', label: 'Since it was copied' },
              { value: 'original', label: 'Original server now' },
            ]}
          />
          <Text size='sm' c='dimmed'>
            Left: {against === 'copy' ? 'after copying' : experiment.source.name}. Right: this experiment. Secrets are
            replaced with numbers.
          </Text>
        </Group>
        {error ? (
          <Alert color='red' icon={faTriangleExclamation}>
            {httpErrorToHuman(error)}
          </Alert>
        ) : !data ? (
          <Spinner.Centered />
        ) : (
          <div className='h-[65vh]'>
            <MonacoDiffEditor
              key={`${row && rowId(row)}:${against}`}
              height='100%'
              width='100%'
              original={data.before}
              modified={data.after}
              options={{
                readOnly: true,
                originalEditable: false,
                minimap: { enabled: false },
                codeLens: false,
                scrollBeyondLastLine: false,
                hideUnchangedRegions: { enabled: true },
              }}
            />
          </div>
        )}
      </Stack>
    </Modal>
  );
}

export function ExportButton({ experiment }: { experiment: ExperimentDetails }) {
  const { run, running } = useAction();

  const download = async () => {
    const report = await getReport(experiment.uuid);
    const name = experiment.name.toLowerCase().replace(/[^a-z0-9]+/g, '-') || 'experiment';
    downloadTextFile(report, `${name}.md`, 'text/markdown');
  };

  return (
    <Button
      variant='default'
      leftSection={<FontAwesomeIcon icon={faFileExport} />}
      loading={running === 'export'}
      onClick={() => void run('export', download)}
    >
      Export report
    </Button>
  );
}

export default function Changes({ experiment }: { experiment: ExperimentDetails }) {
  const queryClient = useQueryClient();
  const { run } = useAction();
  const [selected, setSelected] = useState<string[]>([]);
  const [scope, setScope] = useState<'experiment' | 'all'>('experiment');
  const [search, setSearch] = useState('');
  const [viewed, setViewed] = useState<ChangeRow | null>(null);
  const [reverting, setReverting] = useState<ChangeRow[] | null>(null);

  const isGone = experiment.status === 'deleted';
  const { data, error, isFetching, refetch } = useQuery({
    queryKey: [...changesKey, experiment.uuid, 'list'],
    queryFn: () => getChanges(experiment.uuid),
    // Comparing reads every config and mod on the node, so it only runs when asked for.
    refetchOnWindowFocus: false,
    retry: false,
  });

  const rows = data?.rows ?? [];
  const changed = rows.filter((row) => row.change);
  const found = (scope === 'experiment' ? changed : rows).filter((row) =>
    row.path.toLowerCase().includes(search.toLowerCase()),
  );
  const visible = found.slice(0, maxRows);
  const revertible = changed.filter((row) => row.can_revert);
  const selectable = visible.filter((row) => row.can_revert);
  const chosen = revertible.filter((row) => selected.includes(rowId(row)));
  const isOffline = experiment.server?.state === 'offline';

  const revert = async () => {
    if (!reverting) return;
    const isReverted = await run('revert', () => revertChanges(experiment.uuid, reverting), 'Reverted.');
    // Some items can be reverted even when others fail.
    await queryClient.invalidateQueries({ queryKey: [...changesKey, experiment.uuid] });
    setReverting(null);
    if (isReverted) setSelected([]);
  };

  return (
    <Stack>
      <ConfirmationModal
        opened={!!reverting}
        onClose={() => setReverting(null)}
        title='Revert changes'
        confirm='Revert'
        onConfirmed={revert}
      >
        <Stack>
          <Text>
            This puts {reverting?.length} item(s) back to how they were after copying and discards what you changed in
            them. Files you added are deleted. Worlds and {experiment.source.name} are not affected.
          </Text>
          <Text>Values that the review replaced stay replaced.</Text>
        </Stack>
      </ConfirmationModal>
      <DiffModal
        key={viewed ? rowId(viewed) : ''}
        experiment={experiment}
        row={viewed}
        onClose={() => setViewed(null)}
      />

      {error && (
        <Alert color='red' icon={faTriangleExclamation} title='The changes could not be compared'>
          {httpErrorToHuman(error)}
        </Alert>
      )}
      {isGone && (
        <Alert color='gray' icon={faCodeCompare}>
          The server is gone, so this is the list from its last comparison.
        </Alert>
      )}
      {data?.original_problem && (
        <Alert color='orange' icon={faTriangleExclamation} title='The original is missing from this comparison'>
          {data.original_problem}
        </Alert>
      )}
      {data?.warnings.map((warning) => (
        <Alert key={warning} color='orange' icon={faTriangleExclamation}>
          {warning}
        </Alert>
      ))}

      <Group justify='space-between'>
        <Group>
          {!isGone && (
            <>
              <Button color='red' disabled={!chosen.length || !isOffline} onClick={() => setReverting(chosen)}>
                Revert selected
              </Button>
              <Button
                color='red'
                variant='outline'
                disabled={!revertible.length || !isOffline}
                onClick={() => setReverting(revertible)}
              >
                Revert all
              </Button>
              <Button
                variant='default'
                leftSection={<FontAwesomeIcon icon={faRotate} />}
                loading={isFetching}
                onClick={() => void refetch()}
              >
                Compare again
              </Button>
            </>
          )}
          <ExportButton experiment={experiment} />
        </Group>
        {data && (
          <Text size='sm' c='dimmed'>
            Compared <FormattedTimestamp timestamp={data.compared} />
          </Text>
        )}
      </Group>
      {!isGone && !isOffline && revertible.length > 0 && (
        <Text size='sm' c='dimmed'>
          Stop the experiment to revert changes. A running server overwrites its files when it stops.
        </Text>
      )}

      <Group>
        <SegmentedControl
          value={scope}
          onChange={(value) => setScope(value as 'experiment' | 'all')}
          data={[
            { value: 'experiment', label: `Experiment (${changed.length})` },
            { value: 'all', label: `Including the original (${rows.length})` },
          ]}
        />
        <TextInput
          aria-label='Search changes'
          placeholder='Search'
          value={search}
          onChange={(event) => setSearch(event.currentTarget.value)}
        />
      </Group>

      <ListTable
        loading={isFetching && !data}
        columns={[
          tableSelectionHeader({
            checked: selectable.length > 0 && selectable.every((row) => selected.includes(rowId(row))),
            indeterminate: chosen.length > 0 && chosen.length < selectable.length,
            onChange: (checked) => setSelected(checked ? selectable.map(rowId) : []),
          }),
          { name: 'Experiment' },
          { name: 'Original since then' },
          { name: 'Item' },
          { name: 'Size' },
          { name: '' },
        ]}
        empty={
          <Text c='dimmed'>
            {search || error
              ? 'Nothing to show.'
              : isGone && !data
                ? 'This experiment was never compared.'
                : 'Nothing changed since it was copied. Worlds and values from the review are not compared.'}
          </Text>
        }
      >
        {visible.map((row) => (
          <TableRow key={rowId(row)}>
            <TableSelectionCell
              id={rowId(row)}
              checked={selected.includes(rowId(row))}
              disabled={isGone || !row.can_revert}
              onChange={(checked) =>
                setSelected((current) =>
                  checked ? [...current, rowId(row)] : current.filter((selectedId) => selectedId !== rowId(row)),
                )
              }
            />
            <TableData>
              <ChangeBadge change={row.change} />
            </TableData>
            <TableData>
              <ChangeBadge change={row.original_change} />
            </TableData>
            <TableData>
              <Code>{row.path}</Code>
              <Text size='xs' c='dimmed'>
                {kinds[row.kind]}
                {row.change &&
                  !row.can_revert &&
                  !isGone &&
                  ', cannot be reverted because the original no longer has this version'}
              </Text>
            </TableData>
            <TableData>{row.size === null ? '-' : bytesToString(row.size)}</TableData>
            <TableData>
              {row.is_text && !isGone && (
                <Button size='xs' variant='default' onClick={() => setViewed(row)}>
                  View
                </Button>
              )}
            </TableData>
          </TableRow>
        ))}
      </ListTable>
      {found.length > visible.length && (
        <Text size='sm' c='dimmed'>
          Showing the first {visible.length} of {found.length}. Search to find the others.
        </Text>
      )}
    </Stack>
  );
}
