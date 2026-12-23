import { faPlus, faTrash } from '@fortawesome/free-solid-svg-icons';
import { FontAwesomeIcon } from '@fortawesome/react-fontawesome';
import { useState } from 'react';
import ActionIcon from '@/elements/buttons/ActionIcon.tsx';
import Button from '@/elements/buttons/Button.tsx';
import { TableData, TableRow } from '@/elements/data-display/Table.tsx';
import TitleCard from '@/elements/data-display/TitleCard.tsx';
import Select from '@/elements/input/Select.tsx';
import TextArea from '@/elements/input/TextArea.tsx';
import TextInput from '@/elements/input/TextInput.tsx';
import Group from '@/elements/layout/Group.tsx';
import SegmentedControl from '@/elements/layout/SegmentedControl.tsx';
import Stack from '@/elements/layout/Stack.tsx';
import FormattedTimestamp from '@/elements/time/FormattedTimestamp.tsx';
import Text from '@/elements/typography/Text.tsx';
import {
  addResult,
  deleteResult,
  type ExperimentDetails,
  type Outcome,
  type TestResult,
  updateExperiment,
  updateResult,
  type Verdict,
} from './api.ts';
import { ExportButton } from './Changes.tsx';
import { useAction } from './ExperimentView.tsx';
import ListTable from './ListTable.tsx';

const outcomes: { value: Outcome; label: string }[] = [
  { value: 'pending', label: 'Not tested' },
  { value: 'passed', label: 'Passed' },
  { value: 'failed', label: 'Failed' },
];

function ResultRow({ experiment, result }: { experiment: ExperimentDetails; result: TestResult }) {
  const { run, running } = useAction();
  const [details, setDetails] = useState(result.details);

  const save = (changes: Partial<TestResult>) =>
    run('save', () => updateResult(experiment.uuid, { ...result, details, ...changes }));

  return (
    <TableRow>
      <TableData>
        {result.title}
        <Text size='xs' c='dimmed'>
          Added by {result.created_by_name} <FormattedTimestamp timestamp={result.created} />
        </Text>
      </TableData>
      <TableData>
        <Select
          aria-label={`Outcome of ${result.title}`}
          allowDeselect={false}
          data={outcomes}
          value={result.outcome}
          disabled={!!running}
          onChange={(value) => value && void save({ outcome: value as Outcome })}
        />
      </TableData>
      <TableData>
        <TextInput
          aria-label={`Details of ${result.title}`}
          placeholder='What happened?'
          value={details}
          onChange={(event) => setDetails(event.currentTarget.value)}
          onBlur={() => details !== result.details && void save({})}
        />
      </TableData>
      <TableData>
        <ActionIcon
          aria-label={`Remove ${result.title}`}
          color='red'
          variant='subtle'
          loading={running === 'delete'}
          onClick={() => void run('delete', () => deleteResult(experiment.uuid, result.uuid))}
        >
          <FontAwesomeIcon icon={faTrash} />
        </ActionIcon>
      </TableData>
    </TableRow>
  );
}

export default function Results({ experiment }: { experiment: ExperimentDetails }) {
  const { run, running } = useAction();
  const [title, setTitle] = useState('');
  const [conclusion, setConclusion] = useState(experiment.conclusion);

  const add = async () => {
    if (await run('add', () => addResult(experiment.uuid, title))) setTitle('');
  };

  return (
    <Stack>
      <TitleCard title='Tests'>
        <Stack>
          <form
            onSubmit={(event) => {
              event.preventDefault();
              void add();
            }}
          >
            <Group align='end'>
              <TextInput
                className='flex-1'
                label='What do you want to check?'
                placeholder='Trains keep running after the update'
                maxLength={200}
                value={title}
                onChange={(event) => setTitle(event.currentTarget.value)}
              />
              <Button
                type='submit'
                disabled={!title.trim()}
                loading={running === 'add'}
                leftSection={<FontAwesomeIcon icon={faPlus} />}
              >
                Add test
              </Button>
            </Group>
          </form>
          <ListTable
            columns={[{ name: 'Test' }, { name: 'Outcome' }, { name: 'Details' }, { name: '' }]}
            empty={<Text c='dimmed'>No tests yet.</Text>}
          >
            {experiment.results.map((result) => (
              <ResultRow key={result.uuid} experiment={experiment} result={result} />
            ))}
          </ListTable>
        </Stack>
      </TitleCard>

      <TitleCard title='Conclusion'>
        <Stack>
          <SegmentedControl
            className='self-start'
            value={experiment.verdict ?? ''}
            disabled={running === 'verdict'}
            onChange={(value) =>
              void run('verdict', () => updateExperiment(experiment.uuid, { verdict: value as Verdict | '' }))
            }
            data={[
              { value: '', label: 'Undecided' },
              { value: 'success', label: 'It works' },
              { value: 'failure', label: 'It does not work' },
              { value: 'inconclusive', label: 'Inconclusive' },
            ]}
          />
          <TextArea
            aria-label='Conclusion'
            placeholder='What did you learn, and what should happen on the original server?'
            autosize
            minRows={4}
            value={conclusion}
            onChange={(event) => setConclusion(event.currentTarget.value)}
          />
          <Group>
            <Button
              disabled={conclusion.trim() === experiment.conclusion}
              loading={running === 'conclusion'}
              onClick={() =>
                void run('conclusion', () => updateExperiment(experiment.uuid, { conclusion }), 'Conclusion saved.')
              }
            >
              Save conclusion
            </Button>
            {!['creating', 'deleting', 'failed'].includes(experiment.status) && (
              <ExportButton experiment={experiment} />
            )}
          </Group>
        </Stack>
      </TitleCard>
    </Stack>
  );
}
