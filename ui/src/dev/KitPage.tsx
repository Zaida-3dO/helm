// Every shared part with its states, on one page: the dev server at `?kit=1`. For looking at the kit in
// both themes and a few widths; add `&theme=light` and `&hue=4`. Not in production builds.

import { useState, type ReactNode } from 'react';
import { applyColours, COLOURS_DEFAULT } from '../shell/colours.ts';
import { Badge, Button, Card, Chip, EmptyState, Field, GroupHead, Item, ItemList, LoadFailed, LoadingItems, PillTabs, PlaceHeader, Progress, Segmented, Switch, TextInput, Tile, Toast, type MenuItem } from '../ui/index.ts';
import { IconCheck, IconFlag, IconImage, IconPlay, IconRename, IconSchedules, IconTasks, IconTrash } from '../ui/icons.tsx';
import { FLAG_TONE, Mark, Marks, StarMark, WheelMark } from '../ui/status/index.ts';

const q = new URLSearchParams(location.search);
document.documentElement.dataset.theme = q.get('theme') ?? 'dark';
document.documentElement.dataset.skin = q.get('skin') ?? 'default';
applyColours(document.documentElement, { ...COLOURS_DEFAULT, accentHue: q.get('hue') ? Number(q.get('hue')) : null, tint: q.get('hue') ? 'soft' : 'none' }, q.get('theme') === 'light' ? 'light' : 'dark');

const nothing = () => undefined;
const more = (): MenuItem[] => [
  { id: 'copy', label: 'Copy', onSelect: nothing },
  { id: 'delete', label: 'Delete', danger: true, separator: true, onSelect: nothing },
];
const actions = [
  { id: 'play', icon: <IconPlay size={15} />, label: 'Start now', onClick: nothing },
  { id: 'done', icon: <IconCheck size={15} />, label: 'Done', onClick: nothing },
];
const green = <Tile icon={<IconImage size={16} />} colour="green" />;

function Part({ name, children }: { name: string; children: ReactNode }) {
  return (
    <section style={{ display: 'grid', gap: 10, alignContent: 'start' }}>
      <h2 style={{ margin: 0, fontSize: 'var(--type-lg)' }}>{name}</h2>
      {children}
    </section>
  );
}
const Row = ({ children }: { children: ReactNode }) => <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8, alignItems: 'center' }}>{children}</div>;

export function KitPage() {
  const [on, setOn] = useState(true);
  const [tab, setTab] = useState<'a' | 'b'>('a');
  return (
    <main style={{ height: '100%', overflow: 'auto', padding: 28, display: 'grid', gridTemplateColumns: 'repeat(auto-fit, minmax(min(100%, 420px), 1fr))', gap: '28px 32px' }}>
      <Part name="List item">
        <ItemList>
          <Item lead={green} title="At rest: the end shows time or state" sub="One second line, cut when long" meta="2h" onOpen={nothing} actions={actions} more={more} />
          <Item lead={green} title="Selected" sub="Open beside the list" meta="2h" selected onOpen={nothing} />
          <Item lead={<Tile icon={<IconFlag size={16} />} tone="warn" />} mark="warn" title="Flagged keeps its left mark" sub="Only here" meta="3h" onOpen={nothing} />
          <Item lead={green} off title="Off or on hold" sub="Greyed, still readable" meta="1d" onOpen={nothing} />
        </ItemList>
        <GroupHead count={3}>Loading</GroupHead>
        <LoadingItems rows={2} />
      </Part>
      <Part name="Marks">
        <Card>
          {(
            [
              ['Working', <WheelMark key="w" size={18} state="working" simple />],
              ['Finished, not opened', <StarMark key="s" />],
              ['Draft', <IconRename key="p" size={14} />],
              ['Asking you, alone', null, 'asks'],
              ['May be stuck, and finished', <StarMark key="t" />, 'stuck'],
            ] as const
          ).map(([name, status, flag]) => (
            <div key={name} style={{ display: 'flex', alignItems: 'center', height: 34 }}>
              <span style={{ flex: 1 }}>{name}</span>
              <Marks>
                {flag && (
                  <Mark label={name} tone={FLAG_TONE[flag]}>
                    <IconFlag size={14} filled={flag === 'asks'} />
                  </Mark>
                )}
                {status && <Mark label={name}>{status}</Mark>}
              </Marks>
            </div>
          ))}
        </Card>
      </Part>
      <Part name="Buttons">
        <Row>
          <Button variant="primary">Primary</Button>
          <Button>Normal</Button>
          <Button variant="ghost">Quiet</Button>
          <Button danger>Delete</Button>
          <Button variant="primary" danger>
            Delete
          </Button>
          <Button disabled>Off</Button>
        </Row>
        <Row>
          <Button small variant="primary">
            Small
          </Button>
          <Button small>Small</Button>
          <Button variant="icon" label="Edit">
            <IconRename size={15} />
          </Button>
          <Button variant="icon" label="Edit" pressed>
            <IconRename size={15} />
          </Button>
          <Button variant="icon" label="Delete" className="ui-btn-icon-danger">
            <IconTrash size={15} />
          </Button>
          <Switch label="On" checked={on} onChange={setOn} />
          <Switch label="Off" checked={!on} onChange={(v) => setOn(!v)} />
        </Row>
      </Part>
      <Part name="Tabs, chips, counts">
        <Row>
          <PillTabs
            label="Tabs"
            value={tab}
            onChange={setTab}
            tabs={[
              { id: 'a', label: 'Needs you', count: 5 },
              { id: 'b', label: 'Decided' },
            ]}
          />
          <Segmented
            label="Choice"
            value={tab}
            onChange={setTab}
            options={[
              { value: 'a', label: 'Soft' },
              { value: 'b', label: 'Strong' },
            ]}
          />
        </Row>
        <Row>
          {(['accent', 'second', 'timer', 'ok', 'warn', 'danger', 'plain'] as const).map((t) => (
            <Chip key={t} tone={t}>
              {t}
            </Chip>
          ))}
          <Badge kind="needs">3</Badge>
          <Badge kind="soft">3</Badge>
          <Badge>12</Badge>
        </Row>
        {(['accent', 'second', 'ok'] as const).map((t, i) => (
          <Progress key={t} tone={t} value={30 + i * 25} label={t} />
        ))}
      </Part>
      <Part name="Notices">
        <Toast tone="ok" icon={<IconCheck size={16} />} detail="Plan the garden shed" action={{ label: 'Open', onClick: nothing }} onDismiss={nothing}>
          The drawing is ready
        </Toast>
        <Toast tone="second" detail="Chats may now open it" action={{ label: 'Undo', onClick: nothing }} onDismiss={nothing}>
          A site was added
        </Toast>
        <Toast tone="danger" detail="The disk is full" action={{ label: 'See why', onClick: nothing }} onDismiss={nothing}>
          The backup did not finish
        </Toast>
      </Part>
      <Part name="Form">
        <Card>
          <Field label="Folder" error="This folder is gone. Pick another.">
            {(p) => <TextInput {...p} defaultValue="D:\\old" />}
          </Field>
        </Card>
      </Part>
      <Part name="Place">
        <Card>
          <PlaceHeader icon={<IconTasks size={15} />} title="Tasks" count={4} onFull={nothing} onClose={nothing} />
          <PlaceHeader onBack={nothing} title="Tasks / Garden planner" full onFull={nothing} onClose={nothing} />
        </Card>
      </Part>
      <Part name="Empty and failed">
        <Card>
          <EmptyState icon={<IconSchedules size={22} />} title="Nothing scheduled yet" action={<Button variant="primary">New schedule</Button>}>
            A schedule sends a message at a time you pick.
          </EmptyState>
        </Card>
        <Card>
          <LoadFailed what="The list" why="The server did not answer." onRetry={nothing} />
        </Card>
      </Part>
    </main>
  );
}
