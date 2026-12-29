import { createEffect, createSignal, createUniqueId, For, Show } from 'solid-js';
import type { JSX } from '@solidjs/web';
import {
  apiJson, supportsFeature, visionStatus, type Capabilities, type DiagnosticCommand,
  type JetlinkStatus, type VisionStatus,
} from '@carrot/protocol';
import { Button } from '@carrot/ui';
import type { Locale } from '@/shared/lib/shell-copy';
import '@/shared/ui/system-card';
import { SystemRowContent, type SystemRowProps } from '@/shared/ui/system-row';
import { downloadText } from '../download';
import { MapboxView } from '../mapbox';
import { UploadPreference } from '../preferences';
import { SshKeysView } from '../ssh';
import { overviewLabels } from './overview-labels';
import { createStatuses } from './status';
import { Tmux } from './Tmux';
import './depth.css';
import './overview.css';

const home = '/system/diagnostics';
type Props = {
  locale: Locale; features: Capabilities; href: string; restored: boolean;
  navigate: (href: string, replace?: boolean) => void;
};

function LinkRow(props: SystemRowProps & { href: string }) {
  return <li><a class="system-row system-row--link" href={props.href}><SystemRowContent {...props} /></a></li>;
}

function Disclosure(props: {
  id: string; title: string; detail: string; status?: string;
  focus?: string; restored: boolean; toggle: (id: string) => void; children: JSX.Element;
}) {
  const panel = createUniqueId();
  const open = () => props.focus === props.id;
  let row: HTMLLIElement | undefined;
  // Back restores the link that left this page. Only new links and toggles move focus here.
  let restoring = props.restored;
  createEffect(open, expanded => {
    const skip = restoring;
    restoring = false;
    if (!expanded || skip) return;
    const visit = new AbortController();
    const { signal } = visit;
    const frame = requestAnimationFrame(() => {
      if (!row || document.querySelector('dialog[open]')) return;
      row.querySelector('button')?.focus({ preventScroll: true });
      // A panel grows when its data arrives. Keep it in view until the user does something.
      const growth = new ResizeObserver(() => row?.scrollIntoView({ block: 'nearest' }));
      growth.observe(row);
      signal.addEventListener('abort', () => growth.disconnect());
      for (const type of ['pointerdown', 'wheel', 'touchmove', 'keydown']) {
        window.addEventListener(type, () => visit.abort(), { signal, capture: true, passive: true });
      }
    });
    return () => {
      cancelAnimationFrame(frame);
      visit.abort();
    };
  });
  return (
    <li ref={row} data-disclosure={props.id}>
      <button type="button" class="system-row system-row--button" aria-expanded={open() ? 'true' : 'false'}
        aria-controls={open() ? panel : undefined} onClick={() => props.toggle(props.id)}>
        <SystemRowContent title={props.title} detail={props.detail} status={props.status} />
      </button>
      <Show when={open()}><div id={panel} class="diag-panel">{props.children}</div></Show>
    </li>
  );
}

const commands: DiagnosticCommand[] = [
  'git_status', 'git_branch', 'git_log', 'git_diff', 'uptime', 'disk', 'memory',
];

/** Our own checks: JetLink/Jetson, ONNX compute, diagnostic report and console. */
function ExtraChecks(props: {
  locale: Locale; features: Capabilities; restored: boolean; focus?: string; toggle: (id: string) => void;
}) {
  const t = () => overviewLabels[props.locale];
  const [models, setModels] = createSignal<{ link: JetlinkStatus | null; model?: string }>();
  const [vision, setVision] = createSignal<VisionStatus | null>();
  const [report, setReport] = createSignal<string>();
  const [reportState, setReportState] = createSignal<'idle' | 'loading' | 'failed'>('idle');
  const [output, setOutput] = createSignal<{ command: DiagnosticCommand; content: string }>();
  const [consoleState, setConsoleState] = createSignal<'idle' | 'busy' | 'failed'>('idle');

  createEffect(() => props.features, features => {
    const visit = new AbortController();
    let timer: number | undefined;
    async function readModels() {
      if (!supportsFeature(features, 'get_models')) return;
      try {
        const data = await apiJson('get', '/api/v1/system/models', { signal: visit.signal, timeoutMs: 6000 });
        if (visit.signal.aborted) return;
        const link = data?.jetlink ?? null;
        const id = data?.jetson?.current;
        const name = Array.isArray(data?.jetson?.options)
          ? data.jetson.options.find(option => option.id === id)?.name : undefined;
        setModels({ link, model: name });
      } catch {
        if (!visit.signal.aborted) setModels({ link: null });
      }
    }
    async function readVision() {
      try {
        const data = await visionStatus(visit.signal);
        if (!visit.signal.aborted) setVision(data);
      } catch {
        if (!visit.signal.aborted) setVision(null);
      }
    }
    async function refresh() {
      await Promise.all([readModels(), readVision()]);
      if (visit.signal.aborted || document.hidden) return;
      timer = window.setTimeout(refresh, 5000);
    }
    const visibility = () => { window.clearTimeout(timer); if (!document.hidden) void refresh(); };
    document.addEventListener('visibilitychange', visibility);
    void refresh();
    return () => {
      visit.abort();
      window.clearTimeout(timer);
      document.removeEventListener('visibilitychange', visibility);
    };
  });

  const jetsonStatus = () => {
    if (!supportsFeature(props.features, 'get_models')) return t().unavailable;
    const data = models();
    if (!data) return undefined;
    const link = data.link;
    if (!link) return t().notConnected;
    if (link.severity === 'error') return t().jetsonError;
    if (link.severity === 'warning') return t().jetsonWarning;
    const name = data.model ?? t().jetson;
    if (link.active) return name + ' · ' + t().jetsonActive;
    return link.severity === 'ok' ? name : t().unknown;
  };
  const modes = () => [t().modeCpu, t().modeGpu, t().modeCompare, t().modeTablet];
  const onnxStatus = () => {
    const data = vision();
    if (data === undefined) return undefined;
    if (data === null) return t().unavailable;
    const mode = modes()[data.computeMode ?? 0] ?? t().modeCpu;
    return mode + ' · ' + data.inference.fps.toFixed(1) + ' fps';
  };

  async function loadReport() {
    if (reportState() === 'loading') return;
    setReportState('loading');
    try {
      const data = await apiJson('get', '/api/v1/diagnostics/report', { timeoutMs: 8000 });
      if (typeof data?.content !== 'string' || !data.content.trim()) throw new Error('invalid');
      setReport(data.content);
      setReportState('idle');
    } catch {
      setReportState('failed');
    }
  }
  async function run(name: DiagnosticCommand) {
    if (consoleState() === 'busy') return;
    setConsoleState('busy');
    try {
      const data = await apiJson('post', '/api/v1/diagnostics/console', {
        body: { command: name }, timeoutMs: 12000,
      });
      if (typeof data?.content !== 'string') throw new Error('invalid');
      setOutput({ command: name, content: data.content });
      setConsoleState('idle');
    } catch {
      setConsoleState('failed');
    }
  }
  const row = (id: string) => ({
    id, toggle: props.toggle, restored: props.restored, get focus() { return props.focus; },
  });
  const action = () => 'app-prefs-group__actions diag-actions';

  return (
    <section class="system-action-group" aria-labelledby="diag-ours">
      <h2 class="cw-section-title" id="diag-ours">{t().ours}</h2>
      <ul class="system-list">
        <LinkRow href="/system/models?panel=gpu" title={t().jetson} detail={t().jetsonDetail} status={jetsonStatus()} />
        <LinkRow href="/system/models?panel=onnx" title={t().onnx} detail={t().onnxDetail} status={onnxStatus()} />
        <Disclosure {...row('report')} title={t().report} detail={t().reportDetail}>
          <Show when={supportsFeature(props.features, 'diagnostic_report')} fallback={<p role="status">{t().reportUnsupported}</p>}>
            <Show when={report()} fallback={<>
              <div class={action()}>
                <Button size="sm" variant="secondary" disabled={reportState() === 'loading'} onClick={() => void loadReport()}>
                  {reportState() === 'loading' ? t().reportLoading : t().reportLoad}
                </Button>
              </div>
              <Show when={reportState() === 'failed'}><p role="alert">{t().reportFailed}</p></Show>
            </>}>{text => <>
              <pre tabindex={0} role="region" aria-label={t().report}>{text().trimEnd()}</pre>
              <div class={action()}>
                <Button size="sm" variant="secondary" onClick={() => downloadText('carrot-diagnostics.txt', text(), 'text/plain')}>
                  {t().reportSave}
                </Button>
              </div>
            </>}</Show>
          </Show>
        </Disclosure>
        <Disclosure {...row('console')} title={t().console} detail={t().consoleDetail}>
          <Show when={supportsFeature(props.features, 'run_diagnostic')} fallback={<p role="status">{t().consoleUnsupported}</p>}>
            <div class={action()}>
              <For each={commands}>{name =>
                <Button size="sm" variant="secondary" disabled={consoleState() === 'busy'} onClick={() => void run(name)}>
                  {t().commands[name]}
                </Button>
              }</For>
            </div>
            <Show when={consoleState() === 'failed'}><p role="alert">{t().consoleFailed}</p></Show>
            <Show when={output()}>{value => <>
              <p class="cw-section-label">{t().commands[value().command]}</p>
              <pre tabindex={0} role="region" aria-label={t().commands[value().command]}>{value().content.trimEnd()}</pre>
            </>}</Show>
          </Show>
        </Disclosure>
      </ul>
    </section>
  );
}

export function DiagnosticsView(props: Props) {
  const t = () => overviewLabels[props.locale];
  const { values: status, report } = createStatuses(() => props.features);
  const focus = () => new URLSearchParams(props.href.split('?')[1]).get('focus') ?? undefined;
  const toggle = (id: string) => props.navigate(focus() === id ? home : home + '?focus=' + id, true);
  const number = (n: number) => n.toLocaleString(props.locale);

  // Loading stays blank. A failed read is never shown as zero or disconnected.
  function read<T>(feature: Parameters<typeof supportsFeature>[1], value: T | null | undefined, format: (value: T) => string) {
    if (!supportsFeature(props.features, feature)) return t().unavailable;
    return value === undefined ? undefined : value === null ? t().unknown : format(value);
  }
  const remote = () => read('bluetooth_status', status().bluetooth,
    value => value === 'off' ? t().off : value ? t().connected(number(value)) : t().disconnected);
  const account = () => read('assistant_connection', status().assistant, value => t()[value]);
  const keys = () => read('read_ssh_keys', status().ssh, value => t().keys(number(value)));
  const mapbox = () => read('read_mapbox', status().mapbox, value => value ? t().configured : t().missing);
  const uploads = () => supportsFeature(props.features, 'read_upload_target') || supportsFeature(props.features, 'read_upload_preference');
  const row = (id: string) => ({
    id, toggle, restored: props.restored, get focus() { return focus(); },
  });

  return (
    <div class="diag-page">
      <section class="system-action-group" aria-labelledby="diag-connections">
        <h2 class="cw-section-title" id="diag-connections">{t().connections}</h2>
        <ul class="system-list">
          <LinkRow href={home + '/bluetooth'} title={t().bluetooth} detail={t().bluetoothDetail} status={remote()} />
          <LinkRow href={home + '/assistant'} title={t().assistant} detail={t().assistantDetail} status={account()} />
          <Disclosure {...row('ssh-keys')} title={t().ssh} detail={t().sshDetail} status={keys()}>
            <SshKeysView locale={props.locale} features={props.features} onChange={ssh => report({ ssh })} />
          </Disclosure>
          <Disclosure {...row('mapbox-token')} title={t().mapbox} detail={t().mapboxDetail} status={mapbox()}>
            <MapboxView locale={props.locale} features={props.features} onChange={mapbox => report({ mapbox })} />
          </Disclosure>
          <Disclosure {...row('upload')} title={t().upload} detail={t().uploadDetail}>
            <Show when={uploads()} fallback={<p role="status">{t().uploadUnsupported}</p>}>
              <UploadPreference locale={props.locale} features={props.features} />
            </Show>
          </Disclosure>
        </ul>
      </section>
      <section class="system-action-group" aria-labelledby="diag-checks">
        <h2 class="cw-section-title" id="diag-checks">{t().checks}</h2>
        <ul class="system-list">
          <LinkRow href={home + '/mount'} title={t().mount} detail={t().mountDetail} />
          <LinkRow href={home + '/obd'} title={t().obd} detail={t().obdDetail} />
          <Disclosure {...row('tmux')} title={t().tmux} detail={t().tmuxDetail}>
            <Show when={supportsFeature(props.features, 'capture_tmux')} fallback={<p role="status">{t().tmuxUnsupported}</p>}>
              <Tmux locale={props.locale} features={props.features} />
            </Show>
          </Disclosure>
        </ul>
      </section>
      <ExtraChecks locale={props.locale} features={props.features} restored={props.restored}
        focus={focus()} toggle={toggle} />
    </div>
  );
}
