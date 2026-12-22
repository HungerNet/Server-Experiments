import { faPlay, faTriangleExclamation } from '@fortawesome/free-solid-svg-icons';
import { FontAwesomeIcon } from '@fortawesome/react-fontawesome';
import { useState } from 'react';
import Button from '@/elements/buttons/Button.tsx';
import TitleCard from '@/elements/data-display/TitleCard.tsx';
import Alert from '@/elements/feedback/Alert.tsx';
import Progress from '@/elements/feedback/Progress.tsx';
import Checkbox from '@/elements/input/Checkbox.tsx';
import NumberInput from '@/elements/input/NumberInput.tsx';
import Select from '@/elements/input/Select.tsx';
import TextArea from '@/elements/input/TextArea.tsx';
import TextInput from '@/elements/input/TextInput.tsx';
import Group from '@/elements/layout/Group.tsx';
import SegmentedControl from '@/elements/layout/SegmentedControl.tsx';
import Stack from '@/elements/layout/Stack.tsx';
import Text from '@/elements/typography/Text.tsx';
import { type Chunk, cancelRun, type ExperimentDetails, type Run, startRun } from './api.ts';
import { useAction } from './ExperimentView.tsx';
import { RunTable, useRuns } from './Runs.tsx';

type Unit = 'blocks' | 'chunks';

const dimensions = [
  { value: 'minecraft:overworld', label: 'Overworld' },
  { value: 'minecraft:the_nether', label: 'Nether' },
  { value: 'minecraft:the_end', label: 'End' },
];

/** Reads one place per line: `x z` or `x y z`, and a dimension if it is not the default one. */
function parseChunks(text: string, dimension: string, unit: Unit): { chunks: Chunk[]; error: string | null } {
  const chunks: Chunk[] = [];
  for (const [index, line] of text.split('\n').entries()) {
    const parts = line.split(/[\s,;]+/).filter(Boolean);
    if (!parts.length) continue;

    const ownDimension = parts.at(-1)!.includes(':') ? parts.pop()! : dimension;
    const numbers = parts.map(Number);
    if (![2, 3].includes(numbers.length) || !numbers.every(Number.isFinite)) {
      return { chunks: [], error: `Line ${index + 1} is not like "120 -340" or "120 64 -340".` };
    }
    const [x, z] = [numbers[0], numbers.at(-1)!].map((value) => Math.floor(unit === 'blocks' ? value / 16 : value));
    chunks.push({ dimension: ownDimension, x, z });
  }

  return { chunks, error: null };
}

function StartTest({ experiment }: { experiment: ExperimentDetails }) {
  const { run, running } = useAction();
  const [name, setName] = useState('');
  const [places, setPlaces] = useState('');
  const [dimension, setDimension] = useState(dimensions[0].value);
  const [unit, setUnit] = useState<Unit>('blocks');
  const [radius, setRadius] = useState(0);
  const [regenerate, setRegenerate] = useState(false);
  const [watchMinutes, setWatchMinutes] = useState(2);
  const [startupMinutes, setStartupMinutes] = useState(15);
  const [keepRunning, setKeepRunning] = useState(false);

  const { chunks, error } = parseChunks(places, dimension, unit);
  const count = chunks.length * (2 * radius + 1) ** 2;
  const isOffline = experiment.server?.state === 'offline' && !experiment.server.suspended;

  const start = () =>
    run('start', () =>
      startRun(experiment.uuid, name, {
        chunks,
        radius,
        regenerate: regenerate && chunks.length > 0,
        watch_minutes: watchMinutes,
        startup_minutes: startupMinutes,
        keep_running: keepRunning,
      }),
    );

  return (
    <TitleCard title='Start a test'>
      <form
        onSubmit={(event) => {
          event.preventDefault();
          void start();
        }}
      >
        <Stack>
          <Text size='sm' c='dimmed'>
            Starts the experiment, waits until it is ready, collects the problems in its log, and stops it again.
          </Text>
          <TextInput
            label='Name'
            placeholder='Create 6.0.3'
            maxLength={100}
            value={name}
            onChange={(event) => setName(event.currentTarget.value)}
          />
          <div className='grid grid-cols-1 lg:grid-cols-2 gap-4'>
            <TextArea
              label='Places to load (optional)'
              description='One per line, like "120 -340" or "120 64 -340". Add a dimension if it differs: "120 -340 aether:the_aether".'
              autosize
              minRows={5}
              maxRows={12}
              error={error}
              value={places}
              onChange={(event) => setPlaces(event.currentTarget.value)}
            />
            <Stack>
              <Group align='end'>
                <Select
                  className='flex-1'
                  label='Dimension'
                  allowDeselect={false}
                  data={dimensions}
                  value={dimension}
                  onChange={(value) => value && setDimension(value)}
                />
                <SegmentedControl
                  value={unit}
                  onChange={(value) => setUnit(value as Unit)}
                  data={[
                    { value: 'blocks', label: 'Block coordinates' },
                    { value: 'chunks', label: 'Chunk coordinates' },
                  ]}
                />
              </Group>
              <NumberInput
                label='Also load this many chunks around each place'
                min={0}
                max={8}
                value={radius}
                onChange={(value) => setRadius(Number(value) || 0)}
              />
              <Checkbox
                label='Generate these chunks again'
                description='Deletes the region files around them from the experiment first, 32 × 32 chunks each. Without this, chunks that exist are only loaded.'
                checked={regenerate}
                onChange={(event) => setRegenerate(event.currentTarget.checked)}
              />
              {count > 0 && (
                <Text size='sm' c={count > 400 ? 'red' : 'dimmed'}>
                  Loads up to {count} chunk(s){count > 400 && ', but only 400 are possible'}.
                </Text>
              )}
            </Stack>
          </div>
          <Group align='end'>
            <NumberInput
              label='Watch it for (minutes)'
              min={0}
              max={120}
              value={watchMinutes}
              onChange={(value) => setWatchMinutes(Number(value) || 0)}
            />
            <NumberInput
              label='Startup limit (minutes)'
              min={1}
              max={60}
              value={startupMinutes}
              onChange={(value) => setStartupMinutes(Number(value) || 1)}
            />
            <Checkbox
              className='pb-2'
              label='Leave it running if it passes'
              checked={keepRunning}
              onChange={(event) => setKeepRunning(event.currentTarget.checked)}
            />
          </Group>
          <Group>
            <Button
              type='submit'
              color='green'
              disabled={!name.trim() || !!error || count > 400 || !isOffline || experiment.is_expired}
              loading={running === 'start'}
              leftSection={<FontAwesomeIcon icon={faPlay} />}
            >
              Start test
            </Button>
            {!isOffline && (
              <Text size='sm' c='dimmed'>
                Stop the experiment first, so that its start can be tested.
              </Text>
            )}
          </Group>
        </Stack>
      </form>
    </TitleCard>
  );
}

function RunningTest({ test }: { test: Run }) {
  const { run, running } = useAction();
  const [isCancelled, setIsCancelled] = useState(false);

  const cancel = async () => setIsCancelled(await run('cancel', () => cancelRun(test.uuid)));

  return (
    <TitleCard title={`Running: ${test.name}`}>
      <Stack>
        <Progress indeterminate value={0} />
        <Text size='sm' c='dimmed'>
          {isCancelled ? 'Cancelling' : (test.stage ?? 'Finishing')}
        </Text>
        <Group>
          <Button
            color='red'
            variant='default'
            disabled={isCancelled}
            loading={running === 'cancel'}
            onClick={() => void cancel()}
          >
            Cancel
          </Button>
        </Group>
      </Stack>
    </TitleCard>
  );
}

export default function Tests({ experiment }: { experiment: ExperimentDetails }) {
  const { data, error, loading } = useRuns(experiment.uuid);
  const active = data.find((test) => test.status === 'running');

  return (
    <Stack>
      {active ? (
        <RunningTest key={active.uuid} test={active} />
      ) : (
        experiment.status === 'ready' && <StartTest experiment={experiment} />
      )}
      {experiment.is_expired && experiment.status === 'ready' && (
        <Alert color='orange' icon={faTriangleExclamation}>
          This experiment expired. Extend it on the overview to test it again.
        </Alert>
      )}
      <RunTable
        runs={data}
        loading={loading}
        error={error}
        empty='No tests yet. Test the unchanged copy first, so that later tests can be compared with it.'
      />
    </Stack>
  );
}
