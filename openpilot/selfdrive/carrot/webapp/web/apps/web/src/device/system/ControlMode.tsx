import { createEffect, createSignal, createUniqueId, For, onCleanup, Show } from 'solid-js';
import {
  apiJson, HttpError, supportsFeature, type Capabilities, type ControlModeStatus, type paths,
} from '@carrot/protocol';
import { Button, Checkbox, SelectField } from '@carrot/ui';
import type { Locale } from '@/shared/lib/shell-copy';
import { ConfirmDialog } from '../confirm';
import { labels } from './control-mode-labels';

const modePath = '/api/v1/system/control-mode' satisfies keyof paths;
const switchPath = '/api/v1/system/kova' satisfies keyof paths;
const resetPath = '/api/v1/system/kova/reset' satisfies keyof paths;
const SWITCHES = [
  'KovaLaneCentering', 'KovaLowSpeedCentering', 'KovaCurveSlowdown', 'KovaApproachSlowdown', 'KovaLaunchProfile',
] as const;
type Switch = typeof SWITCHES[number];

function valid(data: ControlModeStatus) {
  if (!data || (data.mode !== 1 && data.mode !== 2) || typeof data.learned !== 'boolean') return false;
  const kova = data.kova;
  return !!kova && typeof kova === 'object' && !Array.isArray(kova)
    && SWITCHES.every(name => typeof kova[name] === 'boolean');
}

type Problem = 'loadFailed' | 'saveFailed';

export function ControlMode(props: { locale: Locale; features: Capabilities | undefined }) {
  const t = () => labels[props.locale];
  const heading = createUniqueId();
  const [status, setStatus] = createSignal<ControlModeStatus>();
  const [problem, setProblem] = createSignal<Problem>();
  const [busy, setBusy] = createSignal(false);
  const [confirm, setConfirm] = createSignal(false);
  const [saved, setSaved] = createSignal(false);
  const supported = () => supportsFeature(props.features, 'read_control_mode');
  const writable = () => supportsFeature(props.features, 'change_control_mode');
  let visit: AbortController | undefined;

  createEffect(() => ({ features: props.features }), ({ features }) => {
    visit?.abort();
    if (!features || !supportsFeature(features, 'read_control_mode')) return;
    const request = visit = new AbortController();
    void (async () => {
      try {
        const data = await apiJson('get', modePath, { signal: request.signal });
        if (request.signal.aborted) return;
        if (!valid(data)) throw new HttpError('invalid');
        setStatus(data);
        setProblem(undefined);
      } catch {
        if (!request.signal.aborted) setProblem('loadFailed');
      }
    })();
    return () => request.abort();
  });
  onCleanup(() => visit?.abort());

  async function write(request: () => Promise<ControlModeStatus>) {
    if (busy() || !writable()) return;
    setBusy(true);
    setProblem(undefined);
    setSaved(false);
    try {
      const data = await request();
      if (!valid(data)) throw new HttpError('invalid');
      setStatus(data);
      setSaved(true);
    } catch {
      setProblem('saveFailed');
    } finally {
      setBusy(false);
    }
  }

  const changeMode = (value: string) => {
    const mode = Number(value) === 2 ? 2 : 1;
    if (mode === status()?.mode) return;
    void write(() => apiJson('patch', modePath, { body: { mode } }));
  };
  const changeSwitch = (name: Switch, enabled: boolean) => {
    if (enabled === status()?.kova[name]) return;
    void write(() => apiJson('patch', switchPath, { body: { name, enabled } }));
  };
  const reset = () => {
    setConfirm(false);
    void write(() => apiJson('post', resetPath, {}));
  };

  return (
    <Show when={supported()}>
      <section class="system-action-group device-control-mode" aria-labelledby={heading}>
        <h2 class="cw-section-label" id={heading}>{t().title}</h2>
        <Show when={status()} fallback={
          <Show when={problem()}>{key => <p role="alert">{t()[key()]}</p>}</Show>
        }>{data => <>
          <p class="cw-supporting-text">{t().hint}</p>
          <Show when={!writable()}><p class="cw-supporting-text" role="status">{t().unsupported}</p></Show>
          <SelectField label={t().mode} value={String(data().mode)} disabled={!writable() || busy()}
            onChange={changeMode}
            options={[{ value: '1', label: t().rust }, { value: '2', label: t().kova }]} />
          <Show when={data().mode === 2}>
            <p class="cw-supporting-text">{t().kovaHint}</p>
            <For each={SWITCHES}>{name =>
              <Checkbox label={t().switches[name]} checked={data().kova[name]}
                disabled={!writable() || busy()} onChange={enabled => changeSwitch(name, enabled)} />
            }</For>
            <div class="app-prefs-group__actions">
              <Button size="sm" variant="secondary" aria-haspopup="dialog"
                disabled={!writable() || busy() || !data().learned}
                onClick={() => setConfirm(true)}>{t().reset}</Button>
              <span class="cw-supporting-text">{data().learned ? t().resetHint : t().resetEmpty}</span>
            </div>
          </Show>
          <Show when={problem()}>{key => <p role="alert">{t()[key()]}</p>}</Show>
          <Show when={saved() && !problem()}><p role="status" class="cw-supporting-text">{t().saved}</p></Show>
          <Show when={confirm()}>
            <ConfirmDialog title={t().reset} lead={t().resetLead} body={t().resetConfirm}
              confirmLabel={t().confirm} cancelLabel={t().cancel} closeLabel={t().close}
              disabled={busy()} variant="danger" onConfirm={reset} onClose={() => setConfirm(false)} />
          </Show>
        </>}</Show>
      </section>
    </Show>
  );
}
