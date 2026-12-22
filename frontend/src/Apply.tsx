import { faCircleInfo, faRotate, faTriangleExclamation } from '@fortawesome/free-solid-svg-icons';
import { FontAwesomeIcon } from '@fortawesome/react-fontawesome';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useState } from 'react';
import { httpErrorToHuman } from '@/api/axios.ts';
import Button from '@/elements/buttons/Button.tsx';
import Badge from '@/elements/data-display/Badge.tsx';
import Table, { TableData, TableRow } from '@/elements/data-display/Table.tsx';
import TitleCard from '@/elements/data-display/TitleCard.tsx';
import Alert from '@/elements/feedback/Alert.tsx';
import Spinner from '@/elements/feedback/Spinner.tsx';
import Checkbox from '@/elements/input/Checkbox.tsx';
import TextInput from '@/elements/input/TextInput.tsx';
import Group from '@/elements/layout/Group.tsx';
import Stack from '@/elements/layout/Stack.tsx';
import { Modal } from '@/elements/modals/Modal.tsx';
import FormattedTimestamp from '@/elements/time/FormattedTimestamp.tsx';
import Code from '@/elements/typography/Code.tsx';
import Text from '@/elements/typography/Text.tsx';
import {
  type Application,
  type AppliedFile,
  type ApplyFile,
  type ApplyPart,
  applyChanges,
  candidatesKey,
  changesKey,
  type ExperimentDetails,
  experimentsKey,
  getApplications,
  getCandidates,
  getPreview,
  type Preview,
  type Selection,
  undoApplication,
} from './api.ts';
import { useAction } from './ExperimentView.tsx';
import ListTable from './ListTable.tsx';

const statuses: Record<Application['status'], { name: string; color: string }> = {
  applying: { name: 'Applying', color: 'blue' },
  applied: { name: 'Applied', color: 'green' },
  failed: { name: 'Failed', color: 'red' },
  undoing: { name: 'Undoing', color: 'blue' },
  undone: { name: 'Undone', color: 'gray' },
  interrupted: { name: 'Interrupted', color: 'orange' },
};

const lineColors: Record<string, string> = {
  '+': 'bg-green-500/15',
  '-': 'bg-red-500/15',
  '@': 'opacity-60',
};

/** Shows a unified diff. Every line starts with the character that says what happens to it. */
function Diff({ text }: { text: string }) {
  return (
    <pre className='m-0 py-2 text-xs font-mono overflow-x-auto rounded bg-black/20'>
      <div className='w-max min-w-full'>
        {text
          .replace(/\n$/, '')
          .split('\n')
          .map((line, index) => (
            <div key={index} className={`px-3 ${lineColors[line[0]] ?? ''}`}>
              {line || ' '}
            </div>
          ))}
      </div>
    </pre>
  );
}

const prefixed = (prefix: string, text: string | null) =>
  text === null ? [] : text.split('\n').map((line) => `${prefix}${line}`);

function partDiff(part: ApplyPart, isNew: boolean): string {
  const context = (text: string) => prefixed(' ', text || null);

  return [
    ...context(part.context_before),
    ...prefixed('-', part.before),
    // A line break at the end of a new file is no line of its own.
    ...prefixed('+', isNew ? (part.after?.replace(/\n$/, '') ?? null) : part.after),
    ...context(part.context_after),
  ].join('\n');
}

function AppliedFiles({ files }: { files: AppliedFile[] }) {
  return files.map((file) => (
    <Stack key={file.path} gap='xs'>
      <Group gap='xs'>
        <Code>{file.path}</Code>
        {file.is_new && <Badge color='green'>New file</Badge>}
      </Group>
      <Diff text={file.diff} />
    </Stack>
  ));
}

function FileCard({
  file,
  chosen,
  onChange,
}: {
  file: ApplyFile;
  chosen: number[];
  onChange: (parts: number[]) => void;
}) {
  const ready = file.parts.flatMap((part, index) => (part.state === 'ready' ? [index] : []));

  return (
    <TitleCard
      title={file.path}
      titleClassName='break-all'
      rightSection={file.is_new ? <Badge color='green'>New file</Badge> : undefined}
    >
      <Stack>
        {ready.length > 1 && (
          <Checkbox
            label={`All ${ready.length} changes that can be applied`}
            checked={chosen.length === ready.length}
            indeterminate={chosen.length > 0 && chosen.length < ready.length}
            onChange={(event) => onChange(event.currentTarget.checked ? ready : [])}
          />
        )}
        {file.parts.map((part, index) => (
          <Stack key={index} gap='xs'>
            {part.state === 'ready' ? (
              <Checkbox
                label={file.is_new ? 'Create this file' : `Line ${part.line}`}
                description={part.has_secret ? 'This contains a secret that was entered in the experiment.' : undefined}
                checked={chosen.includes(index)}
                onChange={(event) =>
                  onChange(
                    event.currentTarget.checked
                      ? [...chosen, index].sort((a, b) => a - b)
                      : chosen.filter((other) => other !== index),
                  )
                }
              />
            ) : (
              <Group gap='xs'>
                <Badge color={part.state === 'done' ? 'gray' : 'orange'}>
                  {part.state === 'done' ? 'Same already' : 'By hand only'}
                </Badge>
                <Text size='sm' c='dimmed'>
                  {part.state === 'done' ? 'The original has this change already.' : part.reason}
                </Text>
              </Group>
            )}
            <Diff text={partDiff(part, file.is_new)} />
          </Stack>
        ))}
      </Stack>
    </TitleCard>
  );
}

function PreviewModal({
  experiment,
  selection,
  preview,
  onClose,
  onApplied,
}: {
  experiment: ExperimentDetails;
  selection: Selection[];
  preview: Preview;
  onClose: () => void;
  onApplied: () => void;
}) {
  const { run, running } = useAction();
  const [name, setName] = useState('');

  const apply = async () => {
    const isApplied = await run(
      'apply',
      () => applyChanges(experiment.uuid, selection, preview.token, name),
      `Applied to ${preview.server_name}.`,
    );
    // A failure can mean that this preview is outdated, so it is never confirmed twice.
    if (isApplied) onApplied();
    else onClose();
  };

  return (
    <Modal opened onClose={onClose} title={`Apply to ${preview.server_name}`} size='xl' closeOnClickOutside={!running}>
      <Stack>
        <Text>
          This is everything that changes on <strong>{preview.server_name}</strong>. Lines with a minus are removed,
          lines with a plus are added. Secrets are replaced with numbers here, but not in the files.
        </Text>
        <AppliedFiles files={preview.files} />
        {!preview.is_stopped && (
          <Alert color='orange' icon={faTriangleExclamation} title={`${preview.server_name} is running`}>
            Stop it and open this preview again. A running server does not read its configs again and may overwrite
            them.
          </Alert>
        )}
        <Text size='sm' c='dimmed'>
          The current version of these files is kept first, so that you can undo this. If a file cannot be written, all
          of them are put back. The server is not started.
        </Text>
        <form
          onSubmit={(event) => {
            event.preventDefault();
            void apply();
          }}
        >
          <Stack>
            <TextInput
              label={`Enter "${preview.server_name}" to confirm`}
              value={name}
              disabled={!preview.is_stopped}
              onChange={(event) => setName(event.currentTarget.value)}
            />
            <Group justify='flex-end'>
              <Button variant='default' disabled={!!running} onClick={onClose}>
                Cancel
              </Button>
              <Button
                type='submit'
                color='red'
                loading={running === 'apply'}
                disabled={!preview.is_stopped || name.trim() !== preview.server_name.trim()}
              >
                Apply {preview.files.length === 1 ? '1 file' : `${preview.files.length} files`}
              </Button>
            </Group>
          </Stack>
        </form>
      </Stack>
    </Modal>
  );
}

function ApplicationModal({
  experiment,
  application,
  onClose,
  onUndone,
}: {
  experiment: ExperimentDetails;
  application: Application;
  onClose: () => void;
  onUndone: () => void;
}) {
  const { run, running } = useAction();
  const [overwrite, setOverwrite] = useState(false);
  const canUndo = application.has_server && ['applied', 'interrupted'].includes(application.status);

  const undo = async () => {
    if (await run('undo', () => undoApplication(application.uuid, overwrite), 'Undone.')) {
      onUndone();
      onClose();
    }
  };

  return (
    <Modal opened onClose={onClose} title={`Changes to ${experiment.source.name}`} size='xl'>
      <Stack>
        {application.error && (
          <Alert color='orange' icon={faTriangleExclamation}>
            {application.error}
          </Alert>
        )}
        <AppliedFiles files={application.files} />
        {canUndo && (
          <>
            <Text>
              Undoing takes these changes back on <strong>{experiment.source.name}</strong>, and deletes files that were
              created. What was changed elsewhere in these files since then stays. Stop the server first.
            </Text>
            <Checkbox
              label='Overwrite files that were changed in the same places since then'
              description='They are replaced with the version from before these changes, and lose everything that was changed after.'
              checked={overwrite}
              onChange={(event) => setOverwrite(event.currentTarget.checked)}
            />
          </>
        )}
        <Group justify='flex-end'>
          <Button variant='default' onClick={onClose}>
            Close
          </Button>
          {canUndo && (
            <Button color='red' loading={running === 'undo'} onClick={() => void undo()}>
              Undo on {experiment.source.name}
            </Button>
          )}
        </Group>
      </Stack>
    </Modal>
  );
}

function History({ experiment, onUndone }: { experiment: ExperimentDetails; onUndone: () => void }) {
  const [viewed, setViewed] = useState<string | null>(null);
  const { data, error } = useQuery({
    // Refreshed by every action, unlike the list of changes.
    queryKey: [...experimentsKey, 'applications', experiment.uuid],
    queryFn: () => getApplications(experiment.uuid),
    refetchInterval: ({ state }) =>
      state.data?.some((application) => ['applying', 'undoing'].includes(application.status)) ? 2000 : false,
  });
  const application = data?.find((other) => other.uuid === viewed);

  return (
    <TitleCard title='Applied so far'>
      {application && (
        <ApplicationModal
          key={application.uuid}
          experiment={experiment}
          application={application}
          onClose={() => setViewed(null)}
          onUndone={onUndone}
        />
      )}
      {error ? (
        <Alert color='red' icon={faTriangleExclamation}>
          {httpErrorToHuman(error)}
        </Alert>
      ) : (
        <ListTable
          loading={!data}
          columns={[{ name: 'Status' }, { name: 'Files' }, { name: 'Applied' }, { name: '' }]}
          empty={<Text c='dimmed'>Nothing was applied to the original yet.</Text>}
        >
          {data?.map((application) => (
            <TableRow key={application.uuid}>
              <TableData>
                <Badge color={statuses[application.status].color}>{statuses[application.status].name}</Badge>
              </TableData>
              <TableData>
                {application.files.length === 1 ? application.files[0].path : `${application.files.length} files`}
              </TableData>
              <TableData>
                <FormattedTimestamp timestamp={application.created} /> by {application.created_by_name}
                {application.undone && (
                  <Text size='xs' c='dimmed'>
                    Undone <FormattedTimestamp timestamp={application.undone} /> by {application.undone_by_name}
                  </Text>
                )}
              </TableData>
              <TableData>
                <Button size='xs' variant='default' onClick={() => setViewed(application.uuid)}>
                  {['applied', 'interrupted'].includes(application.status) ? 'View or undo' : 'View'}
                </Button>
              </TableData>
            </TableRow>
          ))}
        </ListTable>
      )}
    </TitleCard>
  );
}

function Choose({
  experiment,
  onApplied,
  refreshed,
}: {
  experiment: ExperimentDetails;
  onApplied: () => void;
  refreshed: string | null;
}) {
  const { run, running } = useAction();
  const [chosen, setChosen] = useState<Record<string, number[]>>({});
  const [preview, setPreview] = useState<{ preview: Preview; selection: Selection[] } | null>(null);
  const { data, error, isFetching, refetch } = useQuery({
    // The verdict decides whether anything can be applied, and it can change on another tab.
    queryKey: [...candidatesKey, experiment.uuid, experiment.verdict, refreshed],
    queryFn: () => getCandidates(experiment.uuid),
    // Comparing reads every config and mod on both nodes, so it only runs when asked for.
    refetchOnWindowFocus: false,
    retry: false,
  });

  // The numbers of the parts only mean something for the version they were chosen from.
  const key = (file: ApplyFile) => `${file.version}:${file.path}`;
  const files = data?.candidates.files ?? [];
  const excluded = data?.candidates.excluded ?? [];
  const selection: Selection[] = files
    .map((file) => ({ path: file.path, version: file.version, parts: chosen[key(file)] ?? [] }))
    .filter((file) => file.parts.length > 0);
  const count = selection.reduce((sum, file) => sum + file.parts.length, 0);

  const open = () =>
    run('preview', async () => setPreview({ preview: await getPreview(experiment.uuid, selection), selection }));

  if (error) {
    return (
      <Alert color='red' icon={faTriangleExclamation} title='The changes could not be loaded'>
        {httpErrorToHuman(error)}
      </Alert>
    );
  }
  if (!data) return <Spinner.Centered />;

  return (
    <>
      {preview && (
        <PreviewModal
          key={preview.preview.token}
          experiment={experiment}
          {...preview}
          onClose={() => {
            setPreview(null);
            void refetch();
          }}
          onApplied={() => {
            setPreview(null);
            setChosen({});
            onApplied();
          }}
        />
      )}
      {data.problem && (
        <Alert color='orange' icon={faTriangleExclamation} title='Nothing can be applied right now'>
          {data.problem}
        </Alert>
      )}
      {data.candidates.warnings.map((warning) => (
        <Alert key={warning} color='orange' icon={faTriangleExclamation}>
          {warning}
        </Alert>
      ))}
      <Group>
        <Button disabled={!count || !!data.problem} loading={running === 'preview'} onClick={() => void open()}>
          {count === 0 ? 'Preview' : `Preview ${count === 1 ? '1 change' : `${count} changes`}`}
        </Button>
        <Button
          variant='default'
          leftSection={<FontAwesomeIcon icon={faRotate} />}
          loading={isFetching}
          onClick={() => void refetch()}
        >
          Load again
        </Button>
      </Group>
      {files.length === 0 && <Text c='dimmed'>There are no config changes to apply.</Text>}
      {files.map((file) => (
        <FileCard
          key={key(file)}
          file={file}
          chosen={chosen[key(file)] ?? []}
          onChange={(parts) => setChosen((current) => ({ ...current, [key(file)]: parts }))}
        />
      ))}
      {excluded.length > 0 && (
        <TitleCard title={`Not applied from here (${excluded.length})`}>
          <Table columns={[{ name: 'Item' }, { name: 'Why' }]}>
            {excluded.slice(0, 200).map((item) => (
              <TableRow key={`${item.location}:${item.path}`}>
                <TableData>
                  <Code>{item.path}</Code>
                </TableData>
                <TableData>
                  <span className='whitespace-normal'>{item.reason}</span>
                </TableData>
              </TableRow>
            ))}
          </Table>
          {excluded.length > 200 && (
            <Text size='sm' c='dimmed'>
              Showing the first 200. The Changes tab lists all of them.
            </Text>
          )}
        </TitleCard>
      )}
    </>
  );
}

export default function Apply({ experiment }: { experiment: ExperimentDetails }) {
  const queryClient = useQueryClient();
  // Applying and undoing change what is left to apply.
  const [refreshed, setRefreshed] = useState<string | null>(null);
  const refresh = () => {
    setRefreshed(new Date().toISOString());
    void queryClient.invalidateQueries({ queryKey: [...changesKey, experiment.uuid] });
  };

  return (
    <Stack>
      <Alert color='blue' icon={faCircleInfo}>
        Repeat config changes of this experiment on {experiment.source.name}. Only the lines you choose are changed, so
        its own secrets, ports, and later changes stay. Worlds, mods, and scripts are never touched.
      </Alert>
      {experiment.status === 'ready' && <Choose experiment={experiment} onApplied={refresh} refreshed={refreshed} />}
      <History experiment={experiment} onUndone={refresh} />
    </Stack>
  );
}
