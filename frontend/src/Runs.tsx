import {
  faArrowLeft,
  faCodeCompare,
  faFileArrowDown,
  faTrash,
  faTriangleExclamation,
} from '@fortawesome/free-solid-svg-icons';
import { FontAwesomeIcon } from '@fortawesome/react-fontawesome';
import { useQueries, useQuery } from '@tanstack/react-query';
import { type ReactNode, useState } from 'react';
import { useNavigate, useParams, useSearchParams } from 'react-router';
import { httpErrorToHuman } from '@/api/axios.ts';
import Button from '@/elements/buttons/Button.tsx';
import AdminContentContainer from '@/elements/containers/AdminContentContainer.tsx';
import Badge from '@/elements/data-display/Badge.tsx';
import Table, { TableData, TableRow, TableSelectionCell } from '@/elements/data-display/Table.tsx';
import TableLink from '@/elements/data-display/TableLink.tsx';
import TitleCard from '@/elements/data-display/TitleCard.tsx';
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
import { deleteRun, getRun, getRunLog, getRuns, type Issue, type Run, runsKey } from './api.ts';
import { useAction } from './ExperimentView.tsx';
import ListTable from './ListTable.tsx';
import { RunBadge } from './StatusBadge.tsx';

const maxCompared = 4;
/** Rendering thousands of rows makes the page slow. */
const maxRows = 200;

const seconds = (milliseconds: number | null | undefined) =>
  milliseconds == null ? '-' : `${(milliseconds / 1000).toFixed(1)} s`;
const milliseconds = (value: number | null | undefined) => (value == null ? '-' : `${value} ms`);
const plural = (count: number, word: string) => `${count} ${word}${count === 1 ? '' : 's'}`;
const percent = (value: number | null | undefined) => (value == null ? '-' : `${Math.round(value)}%`);

export function useRuns(experiment?: string) {
  const { data, error, isLoading } = useQuery({
    queryKey: [...runsKey, 'list', experiment ?? null],
    queryFn: () => getRuns(experiment),
    refetchInterval: 3000,
  });

  return { data: data ?? [], error: error && httpErrorToHuman(error), loading: isLoading };
}

export function RunTable({
  runs,
  loading,
  error,
  empty,
  withExperiment,
}: {
  runs: Run[];
  loading: boolean;
  error: string | null;
  empty: string;
  withExperiment?: boolean;
}) {
  const navigate = useNavigate();
  const [selected, setSelected] = useState<string[]>([]);
  const chosen = selected.filter((uuid) => runs.some((run) => run.uuid === uuid));

  return (
    <Stack>
      <Group>
        <Button
          variant='default'
          disabled={chosen.length < 2}
          leftSection={<FontAwesomeIcon icon={faCodeCompare} />}
          onClick={() => navigate(`/admin/experiments/runs/compare?runs=${chosen.join(',')}`)}
        >
          Compare selected
        </Button>
        <Text size='sm' c='dimmed'>
          Select two to {maxCompared} tests. The others are compared with the one you select first.
        </Text>
      </Group>
      <ListTable
        loading={loading}
        error={error}
        columns={[
          { name: '' },
          { name: 'Test' },
          ...(withExperiment ? [{ name: 'Experiment' }] : []),
          { name: 'Outcome' },
          { name: 'Version' },
          { name: 'Startup' },
          { name: 'Average tick' },
          { name: 'Problems' },
          { name: 'Started' },
        ]}
        empty={<Text c='dimmed'>{empty}</Text>}
      >
        {runs.map((run) => (
          <TableRow key={run.uuid}>
            <TableSelectionCell
              id={run.uuid}
              checked={chosen.includes(run.uuid)}
              disabled={!run.report || (chosen.length >= maxCompared && !chosen.includes(run.uuid))}
              onChange={(checked) =>
                setSelected(checked ? [...chosen, run.uuid] : chosen.filter((id) => id !== run.uuid))
              }
            />
            <TableData>
              <TableLink to={`/admin/experiments/runs/${run.uuid}`}>{run.name}</TableLink>
            </TableData>
            {withExperiment && (
              <TableData>
                <TableLink to={`/admin/experiments/${run.experiment_uuid}`}>{run.experiment_name}</TableLink>
              </TableData>
            )}
            <TableData>
              <RunBadge status={run.status} />
            </TableData>
            <TableData>{run.report?.minecraft ?? '-'}</TableData>
            <TableData>{seconds(run.report?.startup_ms)}</TableData>
            <TableData>{milliseconds(run.report?.tick_mean_ms)}</TableData>
            <TableData>
              {run.report ? `${plural(run.report.errors, 'error')}, ${plural(run.report.warnings, 'warning')}` : '-'}
            </TableData>
            <TableData>
              <FormattedTimestamp timestamp={run.created} />
            </TableData>
          </TableRow>
        ))}
      </ListTable>
    </Stack>
  );
}

export function AllRuns() {
  const { data, loading, error } = useRuns();
  const [search, setSearch] = useState('');
  const found = data.filter((run) => `${run.name} ${run.experiment_name}`.toLowerCase().includes(search.toLowerCase()));

  return (
    <AdminContentContainer
      title='Test runs'
      subtitle='The tests of every experiment, to compare them with each other.'
      search={search}
      setSearch={setSearch}
      contentRight={<BackButton to='/admin/experiments'>Experiments</BackButton>}
    >
      <RunTable runs={found} loading={loading} error={error} empty='No tests yet.' withExperiment />
    </AdminContentContainer>
  );
}

function BackButton({ to, children }: { to: string; children: ReactNode }) {
  const navigate = useNavigate();

  return (
    <Button variant='default' leftSection={<FontAwesomeIcon icon={faArrowLeft} />} onClick={() => navigate(to)}>
      {children}
    </Button>
  );
}

function IssueModal({ issue, onClose }: { issue: Issue | null; onClose: () => void }) {
  return (
    <Modal opened={!!issue} onClose={onClose} title='Problem' size='80%'>
      <Stack>
        <Text className='break-words'>{issue?.title}</Text>
        <Code block className='max-h-[60vh] overflow-auto'>
          {issue?.detail || 'The log has no details about this.'}
        </Code>
      </Stack>
    </Modal>
  );
}

function IssueTitle({ issue, onOpen }: { issue: Issue; onOpen: () => void }) {
  return (
    <button type='button' className='text-left cursor-pointer hover:underline' onClick={onOpen}>
      <Text component='span' className='break-words line-clamp-3'>
        {issue.title}
      </Text>
      <Text size='xs' c='dimmed' component='span' className='block break-all'>
        {[issue.exception, issue.origin && `in ${issue.origin}`].filter(Boolean).join(', ')}
      </Text>
    </button>
  );
}

function SeverityBadge({ issue }: { issue: Issue }) {
  if (issue.is_mod_problem)
    return (
      <Badge className='min-w-20' color='orange'>
        Mods
      </Badge>
    );

  return issue.severity === 'error' ? (
    <Badge className='min-w-20' color='red'>
      Error
    </Badge>
  ) : (
    <Badge className='min-w-20' color='yellow'>
      Warning
    </Badge>
  );
}

const metrics: { label: string; value: (run: Run) => ReactNode }[] = [
  { label: 'Outcome', value: (run) => <RunBadge status={run.status} /> },
  { label: 'Minecraft', value: ({ report }) => report?.minecraft ?? '-' },
  { label: 'Loader', value: ({ report }) => report?.loader ?? '-' },
  { label: 'Mods', value: ({ report }) => report?.mods ?? '-' },
  { label: 'Startup, with mods', value: ({ report }) => seconds(report?.startup_ms) },
  { label: 'Startup that Minecraft reports', value: ({ report }) => seconds(report?.reported_startup_ms) },
  { label: 'Average tick', value: ({ report }) => milliseconds(report?.tick_mean_ms) },
  { label: 'Slowest 5% of ticks', value: ({ report }) => milliseconds(report?.tick_p95_ms) },
  {
    label: 'Could not keep up',
    value: ({ report }) =>
      report?.behind_count ? `${report.behind_count} times, at most ${seconds(report.behind_max_ms)}` : 'Never',
  },
  {
    label: 'Most memory',
    value: ({ report }) =>
      report?.memory_peak_bytes
        ? `${bytesToString(report.memory_peak_bytes)} of ${bytesToString(report.memory_limit_bytes)}`
        : '-',
  },
  {
    label: 'CPU after startup',
    value: ({ report }) =>
      report?.cpu_average == null ? '-' : `${percent(report.cpu_average)}, at most ${percent(report.cpu_peak)}`,
  },
  {
    label: 'Chunks',
    value: ({ report }) =>
      report?.chunks.length
        ? `${report.chunks.filter((chunk) => chunk.loaded).length} of ${report.chunks.length} loaded`
        : '-',
  },
  { label: 'Errors', value: ({ report }) => report?.errors ?? '-' },
  { label: 'Warnings about mods or with exceptions', value: ({ report }) => report?.warnings ?? '-' },
];

function ChunkTable({ run }: { run: Run }) {
  const chunks = run.report?.chunks ?? [];
  // Failures matter the most and may be far down.
  const sorted = [...chunks].sort(
    (a, b) => Number(a.loaded ?? 1) - Number(b.loaded ?? 1) || Number(b.errors > 0) - Number(a.errors > 0),
  );

  return (
    <TitleCard title='Chunks'>
      <Stack>
        {run.report && run.report.removed_files > 0 && (
          <Text size='sm' c='dimmed'>
            {run.report.removed_files} region file(s) were deleted from the experiment first, so these chunks were
            generated again.
          </Text>
        )}
        <Table
          columns={[
            { name: 'Chunk' },
            { name: 'Starts at block' },
            { name: 'Dimension' },
            { name: 'Outcome' },
            { name: 'Time' },
            { name: 'Errors while loading' },
          ]}
        >
          {sorted.slice(0, maxRows).map((chunk) => (
            <TableRow key={`${chunk.dimension}:${chunk.x}:${chunk.z}`}>
              <TableData>
                {chunk.x}, {chunk.z}
              </TableData>
              <TableData>
                {chunk.x * 16}, {chunk.z * 16}
              </TableData>
              <TableData>{chunk.dimension}</TableData>
              <TableData className='whitespace-normal!'>
                {chunk.loaded === null ? 'Not tested' : chunk.loaded ? 'Loaded' : (chunk.message ?? 'Failed')}
              </TableData>
              <TableData>{seconds(chunk.milliseconds)}</TableData>
              <TableData>{chunk.errors || '-'}</TableData>
            </TableRow>
          ))}
        </Table>
        {sorted.length > maxRows && (
          <Text size='sm' c='dimmed'>
            Showing {maxRows} of {sorted.length}, starting with the ones that had problems.
          </Text>
        )}
      </Stack>
    </TitleCard>
  );
}

function RunDetails({ run }: { run: Run }) {
  const navigate = useNavigate();
  const { run: act, running } = useAction();
  const [opened, setOpened] = useState<Issue | null>(null);
  const [isDeleting, setIsDeleting] = useState(false);
  const report = run.report;
  const issues = report?.issues ?? [];
  const back = `/admin/experiments/${run.experiment_uuid}/tests`;

  const download = async () => {
    const name = `${run.experiment_name}-${run.name}`.toLowerCase().replace(/[^a-z0-9]+/g, '-');
    downloadTextFile(await getRunLog(run.uuid), `${name}.log`, 'text/plain');
  };
  // Leaves before everything is refreshed, because this page cannot load the test anymore.
  const remove = async () => {
    await deleteRun(run.uuid);
    navigate(back);
  };

  return (
    <AdminContentContainer
      title={run.name}
      subtitle={run.experiment_name}
      contentRight={
        <Group>
          <RunBadge status={run.status} />
          <BackButton to={back}>Experiment</BackButton>
          {report && (
            <Button
              variant='default'
              loading={running === 'log'}
              leftSection={<FontAwesomeIcon icon={faFileArrowDown} />}
              onClick={() => void act('log', download)}
            >
              Download log
            </Button>
          )}
          {run.status !== 'running' && (
            <Button
              color='red'
              variant='outline'
              leftSection={<FontAwesomeIcon icon={faTrash} />}
              onClick={() => setIsDeleting(true)}
            >
              Delete
            </Button>
          )}
        </Group>
      }
    >
      <ConfirmationModal
        opened={isDeleting}
        onClose={() => setIsDeleting(false)}
        title='Delete test'
        confirm='Delete'
        onConfirmed={async () => void (await act('delete', remove, 'Deleted.'))}
      >
        This deletes the result of this test and its log. The experiment is not affected.
      </ConfirmationModal>
      <IssueModal issue={opened} onClose={() => setOpened(null)} />
      <Stack>
        {run.status === 'running' && <Text c='dimmed'>{run.stage ?? 'Finishing'}</Text>}
        {run.error && (
          <Alert color='red' icon={faTriangleExclamation} title='The test failed'>
            {run.error}
          </Alert>
        )}
        {report?.was_paused && (
          <Alert color='gray'>
            The server paused itself because nobody was online, so its tick time only covers the time before that.
          </Alert>
        )}
        {report && (
          <>
            <TitleCard title='Measurements'>
              <div className='grid grid-cols-1 lg:grid-cols-2 gap-x-8 gap-y-2'>
                {metrics.map(({ label, value }) => (
                  <div key={label} className='flex flex-wrap justify-between gap-x-4'>
                    <Text c='dimmed'>{label}</Text>
                    <Text component='div' className='text-right break-words min-w-0'>
                      {value(run)}
                    </Text>
                  </div>
                ))}
              </div>
            </TitleCard>
            {report.chunks.length > 0 && <ChunkTable run={run} />}
            <TitleCard title='Problems in the log'>
              <Stack>
                {report.crash_files.length > 0 && (
                  <Text size='sm'>Crash report: {report.crash_files.join(', ')}. The log contains it at its end.</Text>
                )}
                <ListTable
                  columns={[{ name: 'Kind' }, { name: 'Problem' }, { name: 'Times' }]}
                  empty={<Text c='dimmed'>No errors, and no warnings with an exception or about mods.</Text>}
                >
                  {issues.slice(0, maxRows).map((issue) => (
                    <TableRow key={issue.signature}>
                      <TableData>
                        <SeverityBadge issue={issue} />
                      </TableData>
                      <TableData className='w-full whitespace-normal!'>
                        <IssueTitle issue={issue} onOpen={() => setOpened(issue)} />
                      </TableData>
                      <TableData>{issue.count}</TableData>
                    </TableRow>
                  ))}
                </ListTable>
                {(issues.length > maxRows || report.issues_truncated) && (
                  <Text size='sm' c='dimmed'>
                    There are more kinds of problems. Download the log to see all of them.
                  </Text>
                )}
              </Stack>
            </TitleCard>
          </>
        )}
      </Stack>
    </AdminContentContainer>
  );
}

function LoadError({ error }: { error: unknown }) {
  return (
    <AdminContentContainer
      title='Test runs'
      contentRight={<BackButton to='/admin/experiments/runs'>All test runs</BackButton>}
    >
      <Alert color='red' icon={faTriangleExclamation}>
        {httpErrorToHuman(error)}
      </Alert>
    </AdminContentContainer>
  );
}

export function RunView() {
  const { run: uuid } = useParams<'run'>();
  const { data, error } = useQuery({
    queryKey: [...runsKey, 'detail', uuid],
    queryFn: () => getRun(uuid!),
    refetchInterval: ({ state }) => (state.data?.status === 'running' ? 3000 : false),
    retry: false,
  });

  if (error) return <LoadError error={error} />;

  return data ? <RunDetails run={data} /> : <Spinner.Centered />;
}

export function RunComparison() {
  const [params] = useSearchParams();
  const uuids = [...new Set((params.get('runs') ?? '').split(',').filter(Boolean))].slice(0, maxCompared);
  const [scope, setScope] = useState<'different' | 'all'>('different');
  const [search, setSearch] = useState('');
  const [opened, setOpened] = useState<Issue | null>(null);
  const results = useQueries({
    queries: uuids.map((uuid) => ({
      queryKey: [...runsKey, 'detail', uuid],
      queryFn: () => getRun(uuid),
      retry: false,
    })),
  });

  const error = results.find((result) => result.error)?.error;
  if (error) return <LoadError error={error} />;
  const runs = results.flatMap((result) => result.data ?? []);
  if (runs.length < uuids.length) return <Spinner.Centered />;

  const problems = new Map<string, { issue: Issue; counts: number[] }>();
  for (const [index, run] of runs.entries()) {
    for (const issue of run.report?.issues ?? []) {
      const problem = problems.get(issue.signature) ?? { issue, counts: runs.map(() => 0) };
      problem.counts[index] = issue.count;
      problems.set(issue.signature, problem);
    }
  }
  const all = [...problems.values()];
  const different = all.filter(({ counts }) => counts.includes(0));
  const found = (scope === 'different' ? different : all).filter(({ issue }) =>
    `${issue.title} ${issue.exception ?? ''} ${issue.origin ?? ''}`.toLowerCase().includes(search.toLowerCase()),
  );

  const heading = (run: Run) => ({ name: `${run.experiment_name}: ${run.name}` });
  const describe = (counts: number[], index: number) => {
    if (!counts[index])
      return index > 0 && counts[0] ? (
        <Badge className='min-w-fit' color='green'>
          Gone
        </Badge>
      ) : (
        '-'
      );
    return index > 0 && !counts[0] ? (
      <Badge className='min-w-fit' color='red'>
        New, {counts[index]}×
      </Badge>
    ) : (
      `${counts[index]}×`
    );
  };

  return (
    <AdminContentContainer
      title='Compare test runs'
      subtitle={runs.length ? `Compared with ${runs[0].experiment_name}: ${runs[0].name}` : undefined}
      contentRight={<BackButton to='/admin/experiments/runs'>All test runs</BackButton>}
    >
      <IssueModal issue={opened} onClose={() => setOpened(null)} />
      <Stack>
        {runs.some((run) => run.report?.issues_truncated) && (
          <Alert color='orange' icon={faTriangleExclamation}>
            One of these logs has too many kinds of problems to keep all of them, so some may be missing here.
          </Alert>
        )}
        <TitleCard title='Measurements'>
          <Table columns={[{ name: '' }, ...runs.map(heading)]}>
            {metrics.map(({ label, value }) => (
              <TableRow key={label}>
                <TableData>{label}</TableData>
                {runs.map((run) => (
                  <TableData key={run.uuid}>{value(run)}</TableData>
                ))}
              </TableRow>
            ))}
          </Table>
        </TitleCard>
        <TitleCard title='Problems in the logs'>
          <Stack>
            <Group>
              <SegmentedControl
                value={scope}
                onChange={(value) => setScope(value as 'different' | 'all')}
                data={[
                  { value: 'different', label: `Different (${different.length})` },
                  { value: 'all', label: `All (${all.length})` },
                ]}
              />
              <TextInput
                aria-label='Search problems'
                placeholder='Search'
                value={search}
                onChange={(event) => setSearch(event.currentTarget.value)}
              />
            </Group>
            <ListTable
              columns={[{ name: 'Kind' }, { name: 'Problem' }, ...runs.map(heading)]}
              empty={<Text c='dimmed'>{search ? 'Nothing to show.' : 'These tests had the same problems.'}</Text>}
            >
              {found.slice(0, maxRows).map(({ issue, counts }) => (
                <TableRow key={issue.signature}>
                  <TableData>
                    <SeverityBadge issue={issue} />
                  </TableData>
                  <TableData className='w-full whitespace-normal!'>
                    <IssueTitle issue={issue} onOpen={() => setOpened(issue)} />
                  </TableData>
                  {runs.map((run, index) => (
                    <TableData key={run.uuid}>{describe(counts, index)}</TableData>
                  ))}
                </TableRow>
              ))}
            </ListTable>
            {found.length > maxRows && (
              <Text size='sm' c='dimmed'>
                Showing the first {maxRows} of {found.length}. Search to find the others.
              </Text>
            )}
          </Stack>
        </TitleCard>
      </Stack>
    </AdminContentContainer>
  );
}
