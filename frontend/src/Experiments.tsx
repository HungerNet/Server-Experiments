import { faPlus, faVial } from '@fortawesome/free-solid-svg-icons';
import { FontAwesomeIcon } from '@fortawesome/react-fontawesome';
import { useState } from 'react';
import { Route, Routes, useNavigate } from 'react-router';
import Button from '@/elements/buttons/Button.tsx';
import AdminContentContainer from '@/elements/containers/AdminContentContainer.tsx';
import Table, { TableData, TableRow } from '@/elements/data-display/Table.tsx';
import TableLink from '@/elements/data-display/TableLink.tsx';
import Group from '@/elements/layout/Group.tsx';
import SegmentedControl from '@/elements/layout/SegmentedControl.tsx';
import FormattedTimestamp from '@/elements/time/FormattedTimestamp.tsx';
import { useSearchablePaginatedTable } from '@/plugins/resource/useSearchablePaginatedTable.ts';
import { experimentsKey, getExperiments } from './api.ts';
import CreateExperiment from './CreateExperiment.tsx';
import ExperimentView from './ExperimentView.tsx';
import { AllRuns, RunComparison, RunView } from './Runs.tsx';
import StatusBadge, { VerdictBadge } from './StatusBadge.tsx';

type Filter = 'active' | 'previous';

const columns = [
  { name: 'Name' },
  { name: 'Status' },
  { name: 'Result' },
  { name: 'Original server' },
  { name: 'Node' },
  { name: 'Created by' },
  { name: 'Created' },
  { name: 'Expires' },
];

function ExperimentList({ serverUuid }: { serverUuid?: string }) {
  const navigate = useNavigate();
  const [filter, setFilter] = useState<Filter>('active');
  const { data, loading, error, search, setSearch, setPage, setPerPage } = useSearchablePaginatedTable({
    queryKey: [...experimentsKey, 'list', serverUuid ?? null],
    fetcher: (page, search, perPage) => getExperiments(page, perPage, search, filter, serverUuid),
    deps: [filter],
    refetchInterval: 5000,
  });

  return (
    <AdminContentContainer
      title='Experiments'
      subtitle='Isolated copies of servers for trying out changes without touching the original.'
      fullscreen={!!serverUuid}
      titleOrder={serverUuid ? 2 : 1}
      search={search}
      setSearch={setSearch}
      contentRight={
        <Group>
          <Button
            onClick={() => navigate('/admin/experiments/runs')}
            variant='default'
            leftSection={<FontAwesomeIcon icon={faVial} />}
          >
            All test runs
          </Button>
          <Button
            onClick={() => navigate(`/admin/experiments/new${serverUuid ? `?server=${serverUuid}` : ''}`)}
            color='blue'
            leftSection={<FontAwesomeIcon icon={faPlus} />}
          >
            Create
          </Button>
        </Group>
      }
    >
      <SegmentedControl
        mb='md'
        value={filter}
        onChange={(value) => setFilter(value as Filter)}
        data={[
          { value: 'active', label: 'Active' },
          { value: 'previous', label: 'Previous' },
        ]}
      />

      <Table
        columns={columns}
        loading={loading}
        error={error}
        pagination={data}
        onPageSelect={setPage}
        onPerPageSelect={setPerPage}
      >
        {data?.data.map((experiment) => (
          <TableRow key={experiment.uuid}>
            <TableData>
              <TableLink to={`/admin/experiments/${experiment.uuid}`}>{experiment.name}</TableLink>
            </TableData>
            <TableData>
              <StatusBadge experiment={experiment} />
            </TableData>
            <TableData>
              <VerdictBadge verdict={experiment.verdict} />
            </TableData>
            <TableData>
              {experiment.source.uuid ? (
                <TableLink to={`/admin/servers/${experiment.source.uuid}`}>{experiment.source.name}</TableLink>
              ) : (
                `${experiment.source.name} (deleted)`
              )}
            </TableData>
            <TableData>{experiment.node.name}</TableData>
            <TableData>{experiment.created_by}</TableData>
            <TableData>
              <FormattedTimestamp timestamp={experiment.created} />
            </TableData>
            <TableData>
              {experiment.expires ? <FormattedTimestamp timestamp={experiment.expires} /> : 'Never'}
            </TableData>
          </TableRow>
        ))}
      </Table>
    </AdminContentContainer>
  );
}

export function ServerExperiments({ serverUuid }: { serverUuid: string }) {
  return <ExperimentList serverUuid={serverUuid} />;
}

export default function Experiments() {
  return (
    <Routes>
      <Route path='/' element={<ExperimentList />} />
      <Route path='/new' element={<CreateExperiment />} />
      <Route path='/runs' element={<AllRuns />} />
      <Route path='/runs/compare' element={<RunComparison />} />
      <Route path='/runs/:run' element={<RunView />} />
      <Route path='/:id/*' element={<ExperimentView />} />
    </Routes>
  );
}
