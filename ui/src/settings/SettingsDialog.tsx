// The settings frame: a centred dialog with a 200 px list on the left — search on top, then the
// four groups, one icon and name per page — and the chosen page beside it. Under 760 wide the list
// comes first and the page follows it, with a way back; asking for a page opens it straight away. A
// search lists every matching row from every pane under its pane's name, whatever its group (see
// search.ts), under the search box when there is only room for one column. Panes come from the
// registry; each pane decides whether it saves per control or with a Save.

import { useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore } from 'react';
import { useDialog, useShell } from '../shell/context.ts';
import { Dialog, TextInput, useLayer } from '../ui/index.ts';
import { IconSearch, IconSettings } from '../ui/icons.tsx';
import { applySearch, clearHighlight } from './search.ts';
import { SettingsWatchers } from './watchers.tsx';
import { settingsPanes, subscribeSettingsPanes, peekRequestedPane, clearRequestedPane } from './registry.ts';
import { groupSettingsTabs, scrollEdges } from './layout.ts';
import { PANE_ICONS } from './paneIcons.tsx';

export const SETTINGS_DIALOG = 'settings';

export function SettingsDialog() {
  const { open, close } = useDialog(SETTINGS_DIALOG);
  return (
    <>
      <SettingsWatchers />
      {open && <SettingsBody close={close} />}
    </>
  );
}

function SettingsBody({ close }: { close: () => void }) {
  const panes = useSyncExternalStore(subscribeSettingsPanes, settingsPanes);
  const [tab, setTab] = useState<string | null>(peekRequestedPane);
  useEffect(() => clearRequestedPane, []);
  const [query, setQuery] = useState('');
  useLayer('search', true, () => setQuery(''), () => query.length > 0);
  // Searching mounts every pane (their rows are what gets searched), and each pane loads its own
  // data, so wait for a pause in typing before starting.
  const [applied, setApplied] = useState('');
  useEffect(() => {
    if (query.trim() === '') return setApplied('');
    const t = setTimeout(() => setApplied(query), 250);
    return () => clearTimeout(t);
  }, [query]);
  const searching = applied.trim().length > 0;
  const bodyRef = useRef<HTMLDivElement>(null);
  const [hits, setHits] = useState(0);
  const groups = groupSettingsTabs(panes);
  const version = useAppVersion();
  const shown = panes.find((p) => p.id === tab) ?? panes[0];
  const activeGroup = groups.find((g) => shown != null && g.panes.some((p) => p.id === shown.id)) ?? groups[0];
  const current = shown != null && activeGroup?.panes.some((p) => p.id === shown.id) ? shown : activeGroup?.panes[0];
  // The pane that scrolls stays from one page to the next: each page starts at its top.
  useLayoutEffect(() => {
    const scroller = bodyRef.current?.parentElement;
    if (scroller) scroller.scrollTop = 0;
  }, [current?.id]);
  // Under 760 the list comes first and the page follows it; picking a page opens it over the list.
  const gridRef = useRef<HTMLDivElement>(null);
  const [narrow, setNarrow] = useState(false);
  const [pageOpen, setPageOpen] = useState(() => peekRequestedPane() !== null);
  useEffect(() => {
    const el = gridRef.current;
    if (!el) return;
    const update = () => setNarrow(el.clientWidth < 760);
    update();
    const watch = new ResizeObserver(update);
    watch.observe(el);
    return () => watch.disconnect();
  }, []);
  // Switching between the list and a page removes what had the focus; keep it inside the dialog.
  useEffect(() => {
    const grid = gridRef.current;
    if (!narrow || !grid || (document.activeElement && document.activeElement !== document.body)) return;
    (grid.querySelector<HTMLElement>('.settings-back') ?? grid.querySelector<HTMLElement>('[aria-current]') ?? grid.querySelector('input'))?.focus();
  }, [narrow, pageOpen]);
  // Filter the rendered rows after every render and whenever a pane changes its own content
  // (data arriving late), so a search never shows a stale list.
  useLayoutEffect(() => {
    const body = bodyRef.current;
    if (!body) return;
    if (!searching) {
      applySearch(body, '');
      clearHighlight();
      return;
    }
    const run = () => setHits(applySearch(body, applied));
    run();
    let frame = 0;
    const watch = new MutationObserver(() => {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(run);
    });
    watch.observe(body, { childList: true, subtree: true, characterData: true });
    return () => {
      watch.disconnect();
      cancelAnimationFrame(frame);
    };
  }, [applied, searching, panes]);
  useEffect(() => clearHighlight, []);
  // A soft fade on whichever edge of the scrolling pane has more rows beyond it (see styles.css).
  useEffect(() => {
    const body = bodyRef.current;
    const scroller = body?.parentElement;
    if (!body || !scroller) return;
    const update = () => {
      const edges = scrollEdges(scroller.scrollTop, scroller.clientHeight, scroller.scrollHeight);
      scroller.toggleAttribute('data-fade-top', edges.top);
      scroller.toggleAttribute('data-fade-bottom', edges.bottom);
    };
    update();
    scroller.addEventListener('scroll', update, { passive: true });
    const watch = new ResizeObserver(update);
    watch.observe(scroller);
    watch.observe(body);
    return () => {
      scroller.removeEventListener('scroll', update);
      watch.disconnect();
    };
  }, []);
  const footer = (
    <>
      <span className="settings-version" data-testid="settings-version">
        Helm <span className="muted">{version ?? ''}</span>
      </span>
      <span className="settings-foot-note">Runs Claude Code under your own login</span>
    </>
  );
  const list = (
    <nav className="settings-list" aria-label="Settings pages">
      <div className="settings-list-search">
        <TextInput
          type="search"
          placeholder="Search settings"
          aria-label="Search settings"
          value={query}
          onChange={(e) => {
            setQuery(e.target.value);
            setPageOpen(false);
          }}
          data-autofocus=""
        />
        <IconSearch size={14} />
      </div>
      <div className="settings-list-scroll">
        {groups.map((g) => (
          <div key={g.title} className="settings-list-group">
            <div className="settings-list-head">{g.title}</div>
            {g.panes.map((p) => {
              const Icon = PANE_ICONS[p.id] ?? IconSettings;
              const on = !searching && p.id === current?.id;
              return (
                <button
                  key={p.id}
                  type="button"
                  className="settings-list-item"
                  aria-current={on || undefined}
                  data-tab={p.id}
                  data-group={g.title}
                  data-testid="settings-pane-item"
                  onClick={() => {
                    setQuery('');
                    setApplied('');
                    setTab(p.id);
                    setPageOpen(true);
                  }}
                >
                  <Icon size={15} />
                  <span>{p.title}</span>
                </button>
              );
            })}
          </div>
        ))}
      </div>
    </nav>
  );
  const page = (
    <div className="settings-page">
      {narrow && pageOpen && (
        <button type="button" className="settings-back" onClick={() => setPageOpen(false)}>
          All settings
        </button>
      )}
      <div className="settings-body" ref={bodyRef}>
        {panes.length === 0 && <p className="muted">No settings yet.</p>}
        {searching && hits === 0 && (
          <div className="settings-nomatch" data-testid="settings-nomatch">
            <IconSearch size={22} />
            <span>No settings match "{applied.trim()}"</span>
          </div>
        )}
        {searching
          ? panes.map((p) => (
              <section key={p.id} data-testid="settings-pane" data-pane={p.id} data-title={p.title}>
                <h4 className="settings-pane-label">{p.title}</h4>
                {p.render()}
              </section>
            ))
          : current && (
              <section data-testid="settings-pane" data-pane={current.id} data-title={current.title}>
                {current.render()}
              </section>
            )}
      </div>
    </div>
  );
  return (
    <Dialog title="Settings" onClose={close} testId="settings" className="settings-dialog" footer={footer}>
      <div className="settings-grid" ref={gridRef} data-narrow={narrow || undefined} data-searching={(narrow && searching) || undefined}>
        {/* Two fixed places, so the search box stays mounted while results appear under it. */}
        {(!narrow || !pageOpen) && list}
        {(!narrow || pageOpen || searching) && page}
      </div>
    </Dialog>
  );
}

/** The app's version from the host's `app_info`; null until it answers. */
function useAppVersion(): string | null {
  const shell = useShell();
  const [version, setVersion] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    shell
      .api<{ version?: unknown }>('app_info')
      .then((i) => live && setVersion(typeof i?.version === 'string' ? String(i.version) : null))
      .catch(() => undefined);
    return () => {
      live = false;
    };
  }, [shell]);
  return version;
}