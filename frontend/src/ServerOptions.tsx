import type { z } from 'zod';
import {
  faAddressCard,
  faIcons,
  faInfoCircle,
  faNetworkWired,
  faPlay,
  faStopwatch,
  faTriangleExclamation,
  faWrench,
} from '@fortawesome/free-solid-svg-icons';
import { useMemo, useState } from 'react';
import type { adminEggSchema } from '@/lib/schemas/admin/eggs.ts';
import type { adminNodeAllocationSchema } from '@/lib/schemas/admin/nodes.ts';
import type { serverVariableSchema } from '@/lib/schemas/server/startup.ts';
import getBackupConfigurations from '@/api/admin/backup-configurations/getBackupConfigurations.ts';
import getEggs from '@/api/admin/nests/eggs/getEggs.ts';
import getEggVariables from '@/api/admin/nests/eggs/variables/getEggVariables.ts';
import getNests from '@/api/admin/nests/getNests.ts';
import getAvailableNodeAllocations from '@/api/admin/nodes/allocations/getAvailableNodeAllocations.ts';
import getUsers from '@/api/admin/users/getUsers.ts';
import { getEmptyPaginationSet } from '@/api/axios.ts';
import TitleCard from '@/elements/data-display/TitleCard.tsx';
import Alert from '@/elements/feedback/Alert.tsx';
import Spinner from '@/elements/feedback/Spinner.tsx';
import { type FieldDef, FormEngine, useFormEngine } from '@/elements/form-engine/index.ts';
import MultiSelect from '@/elements/input/MultiSelect.tsx';
import Select from '@/elements/input/Select.tsx';
import SegmentedControl from '@/elements/layout/SegmentedControl.tsx';
import Stack from '@/elements/layout/Stack.tsx';
import Text from '@/elements/typography/Text.tsx';
import VariableContainer from '@/elements/VariableContainer.tsx';
import { getExcludedVariables } from '@/lib/domain/eggVariableRules.ts';
import { formatAllocation } from '@/lib/domain/server.ts';
import { queryKeys } from '@/lib/queryKeys.ts';
import { useRuleValidator } from '@/lib/ruleValidator.ts';
import { type AdminServer, adminServerCreateSchema } from '@/lib/schemas/admin/servers.ts';
import { serializeForApi } from '@/lib/serialization/api-transform.ts';
import { useEggDefaults, useServerFormFields } from '@/pages/admin/servers/serverFormValues.tsx';
import { useInfiniteSearchableResource } from '@/plugins/resource/useInfiniteSearchableResource.ts';
import { useResource } from '@/plugins/resource/useResource.ts';
import { useAuth } from '@/providers/AuthProvider.tsx';
import { useTranslations } from '@/providers/TranslationProvider.tsx';
import { experimentsKey } from './api.ts';

const FORM_ID = 'dev.hungernet.serverexperiments.create';

declare module '@/elements/form-engine/types.ts' {
  interface RegisteredFormIds {
    [FORM_ID]: true;
  }
}

type Values = z.infer<typeof adminServerCreateSchema>;
type Variable = z.infer<typeof serverVariableSchema>;
type Allocation = z.infer<typeof adminNodeAllocationSchema>;

const MIB = 1024 * 1024;

/** What the copy starts with: the original's settings, without the ones both servers would fight over. */
function initialValues(
  original: AdminServer,
  ownerUuid: string,
  source: { size: number; allocations: number },
): Values {
  return {
    name: `${original.name} experiment`.slice(0, 255),
    externalId: null,
    description: `Experiment copied from ${original.name}`,
    nodeUuid: '',
    ownerUuid,
    eggUuid: original.egg.uuid,
    backupConfigurationUuid: null,
    allocationUuid: null,
    allocationUuids: [],
    limits: {
      cpu: original.limits.cpu || 200,
      memory: original.limits.memory || 4096,
      memoryOverhead: original.limits.memoryOverhead,
      swap: original.limits.swap,
      disk: Math.max(original.limits.disk, Math.ceil((source.size * 1.25) / MIB), 1024),
      ioWeight: original.limits.ioWeight,
      bandwidth: { upload: 0, download: 0 },
    },
    pinnedCpus: [],
    startup: original.startup,
    image: original.image,
    labels: {},
    timezone: original.timezone,
    hugepagesPassthroughEnabled: false,
    kvmPassthroughEnabled: false,
    featureLimits: { allocations: source.allocations, databases: 0, backups: 2, schedules: 0 },
    skipInstaller: true,
    startOnCompletion: false,
    variables: [],
  };
}

/** The state behind the settings of the experiment's server. */
export function useServerOptions(
  original: AdminServer,
  originalVariables: Variable[],
  source: { size: number; allocations: number },
  nodeUuid: string | null,
) {
  const { user } = useAuth();
  const [initial] = useState(() => initialValues(original, user?.uuid ?? '', source));
  const [values, setValues] = useState(initial);
  const [isValid, setIsValid] = useState(true);
  const [edits, setEdits] = useState<Record<string, string>>({});
  const [nestUuid, setNestUuid] = useState<string | null>(original.nest.uuid);
  const [allocations, setAllocations] = useState<{ nodeUuid: string; primary: string | null; additional: string[] }>();

  const form = useFormEngine<Values>(FORM_ID, {
    schema: adminServerCreateSchema.unwrap(),
    mode: 'uncontrolled',
    initialValues: initial,
    onValuesChange: (values) => {
      setValues(values);
      setIsValid(form.isValid());
    },
  });
  form.watch('eggUuid', ({ value }) => {
    if (value === original.egg.uuid) {
      form.setFieldValue('image', original.image);
      form.setFieldValue('startup', original.startup);
    }
  });

  const isOriginalEgg = values.eggUuid === original.egg.uuid;
  const { data: eggVariables } = useResource({
    queryKey: [...experimentsKey, 'egg-variables', values.eggUuid],
    queryFn: () => getEggVariables(nestUuid!, values.eggUuid),
    enabled: !isOriginalEgg && !!nestUuid && !!values.eggUuid,
  });
  const variables = useMemo<Variable[] | undefined>(() => {
    if (isOriginalEgg) return originalVariables;

    return eggVariables?.map((variable) => ({
      ...variable,
      isEditable: true,
      // Eggs of the same game often share variables, such as the Minecraft version.
      value:
        originalVariables.find((known) => known.envVariable === variable.envVariable)?.value ??
        variable.defaultValue ??
        '',
    }));
  }, [isOriginalEgg, originalVariables, eggVariables]);

  const validator = useRuleValidator();
  const ruleVariables = (variables ?? []).map((variable) => ({
    envVariable: variable.envVariable,
    rules: variable.rules,
    value: edits[variable.envVariable] ?? variable.value,
  }));
  const validation = validator?.validate(ruleVariables);
  const excluded = validation?.excluded ?? getExcludedVariables(ruleVariables);
  // The original already runs with its values, so only edited ones have to follow the rules.
  const errors = Object.fromEntries(
    Object.entries(validation?.errors ?? {}).filter(([name]) => !isOriginalEgg || name in edits),
  );

  // Allocations belong to a node, so a selection does not survive choosing another one.
  const picked = allocations?.nodeUuid === nodeUuid ? allocations : undefined;
  const isPicking = !!allocations;

  return {
    form,
    values,
    original,
    nodeUuid,
    nestUuid,
    setNestUuid,
    variables,
    edits,
    setEdit: (name: string, value: string) => setEdits((current) => ({ ...current, [name]: value })),
    errors,
    excluded,
    isPicking,
    picked,
    setAllocations,
    source,
    isValid: isValid && !!values.eggUuid && !!variables && !Object.keys(errors).length,
    build: () => ({
      ...(serializeForApi(adminServerCreateSchema, {
        ...form.getTransformedValues(),
        variables: ruleVariables.map(({ envVariable, value }) => ({ envVariable, value })),
      }) as Record<string, unknown>),
      allocation_uuids: isPicking ? [picked?.primary, ...(picked?.additional ?? [])].filter((uuid) => !!uuid) : null,
    }),
  };
}

type Options = ReturnType<typeof useServerOptions>;

const copyFields: FieldDef<Values>[] = [
  {
    type: 'switch',
    name: 'startOnCompletion',
    label: 'Start once unlocked',
    description: 'The experiment stays locked until you have reviewed its configs, and starts right after that.',
  },
  {
    type: 'switch',
    name: 'skipInstaller',
    label: 'Skip egg install script',
    description:
      'The files are copied, so a copy does not need it. Turn this off to run the script on top of the copied files, for example to install another version or loader.',
  },
];

function Allocations({ options }: { options: Options }) {
  const { t } = useTranslations();
  const { nodeUuid, isPicking, picked, setAllocations, source } = options;
  const resource = {
    queryKey: queryKeys.admin.nodes.availableAllocations(nodeUuid ?? ''),
    fetcher: (page: number, search: string): Promise<Pagination<Allocation>> =>
      nodeUuid ? getAvailableNodeAllocations(nodeUuid, page, search) : Promise.resolve(getEmptyPaginationSet()),
    canRequest: isPicking && !!nodeUuid,
  };
  const primary = useInfiniteSearchableResource<Allocation>(resource);
  const additional = useInfiniteSearchableResource<Allocation>(resource);
  const pick = (change: { primary?: string | null; additional?: string[] }) =>
    setAllocations({
      nodeUuid: nodeUuid ?? '',
      primary: picked?.primary ?? null,
      additional: picked?.additional ?? [],
      ...change,
    });

  return (
    <TitleCard title={t('pages.admin.servers.tabs.general.page.card.allocations', {})} icon={faNetworkWired}>
      <Stack>
        <SegmentedControl
          value={isPicking ? 'pick' : 'automatic'}
          onChange={(value) => (value === 'pick' ? pick({}) : setAllocations(undefined))}
          data={[
            { value: 'automatic', label: 'Automatic' },
            { value: 'pick', label: 'Choose' },
          ]}
        />
        {!isPicking && (
          <Text size='sm' c='dimmed'>
            The experiment gets {source.allocations} unused allocation(s) on one IP address, as many as the original
            has.
          </Text>
        )}
        {isPicking && (
          <div className='grid grid-cols-1 md:grid-cols-2 gap-4'>
            <Select
              label={t('common.form.primaryAllocation', {})}
              disabled={!nodeUuid}
              data={primary.items
                .filter((allocation) => !picked?.additional.includes(allocation.uuid))
                .map((allocation) => ({ label: formatAllocation(allocation), value: allocation.uuid }))}
              searchable
              searchValue={primary.search}
              onSearchChange={primary.setSearch}
              infiniteScroll={primary.infiniteScroll}
              allowDeselect
              value={picked?.primary ?? null}
              onChange={(uuid) => pick(uuid ? { primary: uuid } : { primary: null, additional: [] })}
            />
            <MultiSelect
              label={t('common.form.additionalAllocations', {})}
              disabled={!picked?.primary}
              data={additional.items
                .filter((allocation) => allocation.uuid !== picked?.primary)
                .map((allocation) => ({ label: formatAllocation(allocation), value: allocation.uuid }))}
              searchable
              searchValue={additional.search}
              onSearchChange={additional.setSearch}
              infiniteScroll={additional.infiniteScroll}
              value={picked?.additional ?? []}
              onChange={(uuids) => pick({ additional: uuids })}
            />
          </div>
        )}
        {isPicking && !picked?.primary && (
          <Alert color='yellow' icon={faTriangleExclamation}>
            Without an allocation, nobody can join the experiment.
          </Alert>
        )}
      </Stack>
    </TitleCard>
  );
}

function Variables({ options }: { options: Options }) {
  const { t } = useTranslations();
  const { values, variables, excluded, edits, setEdit, errors } = options;

  return (
    <TitleCard
      title={t('pages.admin.servers.tabs.general.page.card.variables', {})}
      icon={faPlay}
      className='col-span-full'
    >
      {!values.eggUuid ? (
        <Alert>{t('pages.admin.servers.tabs.general.page.alert.selectEggForVariables', {})}</Alert>
      ) : !variables ? (
        <Spinner.Centered />
      ) : (
        <div className='grid grid-cols-1 xl:grid-cols-2 gap-4'>
          {variables
            .filter((variable) => !excluded.has(variable.envVariable))
            .map((variable) => (
              <VariableContainer
                key={`${values.eggUuid}-${variable.envVariable}`}
                variable={variable}
                overrideReadonly
                value={edits[variable.envVariable] ?? variable.value}
                error={errors[variable.envVariable]}
                setValue={(value) => setEdit(variable.envVariable, value)}
              />
            ))}
        </div>
      )}
    </TitleCard>
  );
}

/** The panel's own fields for creating a server, filled in with the original's settings. */
export default function ServerOptions({ options }: { options: Options }) {
  const { t } = useTranslations();
  const { user } = useAuth();
  const { form, values, original, nodeUuid, nestUuid, setNestUuid } = options;

  const users = useInfiniteSearchableResource({
    queryKey: queryKeys.admin.users.all(),
    fetcher: (page, search) => getUsers(page, search),
    defaultSearchValue: user?.username,
  });
  const nests = useInfiniteSearchableResource({
    queryKey: queryKeys.admin.nests.all(),
    fetcher: (page, search) => getNests(page, search),
    defaultSearchValue: original.nest.name,
  });
  const eggs = useInfiniteSearchableResource<z.infer<typeof adminEggSchema>>({
    queryKey: nestUuid ? queryKeys.admin.nests.eggs(nestUuid) : ['admin', 'nests', 'eggs'],
    fetcher: (page, search) => (nestUuid ? getEggs(nestUuid, page, search) : Promise.resolve(getEmptyPaginationSet())),
    defaultSearchValue: original.egg.name,
    deps: [nestUuid],
  });
  const backupConfigurations = useInfiniteSearchableResource({
    queryKey: queryKeys.admin.backupConfigurations.all(),
    fetcher: (page, search) => getBackupConfigurations(page, search),
  });
  useEggDefaults(form, eggs, values.eggUuid, { skip: values.eggUuid === original.egg.uuid });

  const { basicInfoFields, serverAssignmentFields, resourceLimitsFields, serverConfigFields, featureLimitsFields } =
    useServerFormFields<Values>({
      // The fields for creating a server also choose a node, which happens elsewhere on this page.
      mode: 'update',
      form,
      users,
      nests,
      eggs,
      backupConfigurations,
      canReadUsers: true,
      canReadNests: true,
      canReadEggs: true,
      canReadBackupConfigurations: true,
      selectedNestUuid: nestUuid,
      setSelectedNestUuid: setNestUuid,
      eggImages: eggs.items.find((egg) => egg.uuid === values.eggUuid)?.dockerImages ?? {},
      nodeUuid: nodeUuid ?? '',
    });

  const { cpu, memory, disk } = values.limits;
  const notTakenOver = [
    Object.keys(original.labels).length > 0 && 'container labels',
    original.pinnedCpus.length > 0 && 'pinned CPUs',
    original.hugepagesPassthroughEnabled && 'hugepages',
    original.kvmPassthroughEnabled && 'KVM',
    !!(original.limits.bandwidth?.upload || original.limits.bandwidth?.download) && 'bandwidth limits',
  ].filter((name) => !!name);

  return (
    <>
      {notTakenOver.length > 0 && (
        <Alert color='blue' icon={faInfoCircle} title='Not taken over from the original'>
          The original also has {notTakenOver.join(', ')}. Both servers could get in each other’s way with the same
          values, so they are left empty. You can set them with the advanced options.
        </Alert>
      )}
      <div className='grid grid-cols-1 md:grid-cols-2 gap-4'>
        <TitleCard title={t('pages.admin.servers.tabs.general.page.card.basicInformation', {})} icon={faInfoCircle}>
          <FormEngine form={form} fields={basicInfoFields} />
        </TitleCard>
        <TitleCard title={t('pages.admin.servers.tabs.general.page.card.serverAssignment', {})} icon={faAddressCard}>
          <Stack>
            <FormEngine form={form} fields={serverAssignmentFields} />
            {values.ownerUuid !== user?.uuid && (
              <Alert color='yellow' icon={faTriangleExclamation}>
                The owner can use this experiment like any of their servers once it is unlocked, including its copied
                files.
              </Alert>
            )}
          </Stack>
        </TitleCard>
        <TitleCard title={t('pages.admin.servers.tabs.general.page.card.resourceLimits', {})} icon={faStopwatch}>
          <Stack>
            <FormEngine form={form} fields={resourceLimitsFields} />
            {(!cpu || !memory || !disk) && (
              <Alert color='yellow' icon={faTriangleExclamation}>
                0 means no limit, so the experiment can slow down or stop other servers on its node.
              </Alert>
            )}
          </Stack>
        </TitleCard>
        <TitleCard title={t('pages.admin.servers.tabs.general.page.card.serverConfiguration', {})} icon={faWrench}>
          <FormEngine form={form} fields={[...serverConfigFields, ...copyFields]} />
        </TitleCard>
        <TitleCard title={t('pages.admin.servers.tabs.general.page.card.featureLimits', {})} icon={faIcons}>
          <FormEngine form={form} fields={featureLimitsFields} />
        </TitleCard>
        <Allocations options={options} />
        <Variables options={options} />
      </div>
    </>
  );
}
