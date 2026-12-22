import { useEffect, useState } from 'react';
import { httpErrorToHuman } from '@/api/axios.ts';
import Button from '@/elements/buttons/Button.tsx';
import NumberInput from '@/elements/input/NumberInput.tsx';
import Group from '@/elements/layout/Group.tsx';
import Stack from '@/elements/layout/Stack.tsx';
import ResourceView from '@/elements/ResourceView.tsx';
import { useResource } from '@/plugins/resource/useResource.ts';
import { useToast } from '@/providers/ToastProvider.tsx';
import { experimentsKey, getSettings, type Settings, updateSettings } from './api.ts';

function SettingsForm({ initial }: { initial: Settings }) {
  const { addToast } = useToast();
  const [settings, setSettings] = useState(initial);
  const [saving, setSaving] = useState(false);

  useEffect(() => setSettings(initial), [initial]);

  const change = (key: keyof Settings) => (value: number | string) =>
    setSettings((current) => ({ ...current, [key]: Number(value) || 0 }));

  const save = () => {
    setSaving(true);
    updateSettings(settings)
      .then((saved) => {
        setSettings(saved);
        addToast('Settings saved.', 'success');
      })
      .catch((error) => addToast(httpErrorToHuman(error), 'error'))
      .finally(() => setSaving(false));
  };

  return (
    <Stack>
      <NumberInput
        label='Experiments at a time'
        description='Counts every experiment that still has a server, on all nodes.'
        min={1}
        max={100}
        value={settings.max_experiments}
        onChange={change('max_experiments')}
      />
      <NumberInput
        label='Default expiry in days'
        description='Expired experiments are stopped, never deleted. 0 means they do not expire.'
        min={0}
        max={365}
        value={settings.default_expiry_days}
        onChange={change('default_expiry_days')}
      />
      <NumberInput
        label='Disk space to keep free'
        description='Share of the node that has to stay free after a copy.'
        min={0}
        max={90}
        suffix='%'
        value={settings.disk_reserve_percent}
        onChange={change('disk_reserve_percent')}
      />
      <Group>
        <Button onClick={save} loading={saving}>
          Save
        </Button>
      </Group>
    </Stack>
  );
}

export default function ExperimentSettings() {
  const resource = useResource({ queryKey: [...experimentsKey, 'settings'], queryFn: getSettings });

  return <ResourceView resource={resource}>{(settings) => <SettingsForm initial={settings} />}</ResourceView>;
}
