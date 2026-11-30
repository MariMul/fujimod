import { For, Show, createSignal } from 'solid-js';

import {
  LOOK_NAMES,
  LookStyles,
  designLook,
  lookClass,
  setDesignLook,
  type Look,
} from '../../design/looks';
import { CameraScreen } from '../../design/screen';
import type { UnifiedState } from '../../docs/design/custom-settings-editor/model';
import { UnifiedEditor } from '../../docs/design/custom-settings-editor/unified-editor';
import { SiteFrame } from '../../ui/SiteFrame';
import type { PlaybackEngine } from '../playback/engine';
import { PlaybackDemo } from '../playback/PlaybackDemo';
import type { ConvertedJpeg, Photo, ThemeMode } from '../playback/types';
import { EDITOR_HINTS, createdFrame, editorHintKey, editorKey, lookOf, openEditor } from './host';
import '../../home/site.css';
import './playback-editor.css';

const PLAYBACK_LOOKS: readonly (readonly [ThemeMode, string])[] = [
  ['fuji', 'Fuji dark'],
  ['default', 'Focal'],
  ['glass', 'Glass'],
];

/** The chosen look: one of playback's themes or one of the design kit's looks. */
type Chosen = { family: 'playback'; theme: ThemeMode } | { family: 'editor'; look: Look };

const FADE_MS = 150;

/** /features/playback-editor/: the playback demo with the custom settings editor as its RAW
 * CONVERSION. Q → RAW CONVERSION opens the editor over the screen on the frame or burst;
 * CREATE JPEG adds the developed JPEG to playback; DISP/BACK or PLAY returns. */
export default function PlaybackEditorFeature() {
  let engine: PlaybackEngine | undefined;
  let editorBox: HTMLDivElement | undefined;
  const [editor, setEditor] = createSignal<UnifiedState | null>(null);
  const [closing, setClosing] = createSignal(false);
  const [chosen, setChosen] = createSignal<Chosen>({ family: 'playback', theme: 'fuji' });
  let frames: Photo[] = [];
  let start: Photo | null = null;
  let made: ConvertedJpeg[] = [];

  /* The JPEG is what the editor shows: its developed picture canvas. */
  const capture = (): string | null => {
    const canvas = editorBox?.querySelector<HTMLCanvasElement>('canvas[width="720"][height="480"]');
    try {
      return canvas?.toDataURL('image/jpeg', 0.9) ?? null;
    } catch {
      return null;
    }
  };

  const update = (next: UnifiedState) => {
    const prev = editor();
    if (!prev || closing()) return;
    setEditor(next);
    const k = createdFrame(prev, next);
    const source = frames[k - 1];
    const src = k ? capture() : null;
    if (source && src) made.push({ source, src, look: lookOf(next) });
  };

  const close = () => {
    setClosing(true);
    setTimeout(() => {
      const back = start;
      const jpegs = made;
      made = [];
      setEditor(null);
      setClosing(false);
      if (back) engine?.addConverted(back, jpegs);
    }, FADE_MS);
  };

  const attach = (e: PlaybackEngine) => {
    engine = e;
    e.rawHandoff = (raws, first) => {
      frames = raws;
      start = first;
      made = [];
      e.focusPhoto(first);
      setEditor(openEditor(raws, first));
    };
    e.keyOverride = (k) => {
      const s = editor();
      if (!s) return false;
      if (closing()) return true;
      const r = editorKey(s, k);
      if (r.exit) close();
      else if (r.next !== s) update(r.next);
      return true;
    };
  };

  const choose = (c: Chosen) => {
    setChosen(c);
    if (c.family === 'playback') engine?.setOption('theme', c.theme);
    else {
      engine?.setOption('theme', 'default');
      setDesignLook.look(c.look);
      if (c.look === 'fujimod') setDesignLook.uppercase(true);
    }
  };

  const pageLookClass = () => {
    const c = chosen();
    if (c.family === 'editor') return lookClass();
    return `pbe-look-${c.theme} fm-upper${c.theme === 'fuji' ? ' fm-square' : ''}`;
  };

  const lookRow = () => {
    const c = chosen();
    const look = designLook();
    return (
      <>
        <div class="opt-row">
          <span class="lbl">Look</span>
          <span class="pbe-looks">
            <span class="grp">
              <i>Playback</i>
              <span class="seg">
                <For each={PLAYBACK_LOOKS}>
                  {([theme, label]) => (
                    <button
                      type="button"
                      aria-pressed={c.family === 'playback' && c.theme === theme ? 'true' : 'false'}
                      onClick={() => choose({ family: 'playback', theme })}
                    >
                      {label}
                    </button>
                  )}
                </For>
              </span>
            </span>
            <span class="grp">
              <i>Editor</i>
              <span class="seg">
                <For each={LOOK_NAMES}>
                  {([value, label]) => (
                    <button
                      type="button"
                      aria-pressed={c.family === 'editor' && c.look === value ? 'true' : 'false'}
                      onClick={() => choose({ family: 'editor', look: value })}
                    >
                      {label}
                    </button>
                  )}
                </For>
              </span>
            </span>
          </span>
        </div>
        <Show when={c.family === 'editor'}>
          <Show when={look.look === 'glass'}>
            <For
              each={
                [
                  ['Opacity', look.opacity, setDesignLook.opacity],
                  ['Contrast', look.contrast, setDesignLook.contrast],
                  ['Lightness', look.lightness, setDesignLook.lightness],
                ] as const
              }
            >
              {([label, value, set]) => (
                <div class="opt-row">
                  <span class="lbl">{label}</span>
                  <span class="pbe-range">
                    <input
                      type="range"
                      min="0"
                      max="100"
                      aria-label={label}
                      value={Math.round(value * 100)}
                      onInput={(e) => set(Number(e.currentTarget.value) / 100)}
                    />
                    <output>{Math.round(value * 100)}</output>
                  </span>
                </div>
              )}
            </For>
          </Show>
          <div class="opt-row">
            <label class="lbl" for="pbe-rounded">
              Rounded corners
            </label>
            <input
              id="pbe-rounded"
              type="checkbox"
              class="switch"
              checked={look.rounded}
              onChange={(e) => setDesignLook.rounded(e.currentTarget.checked)}
            />
          </div>
          <div class="opt-row">
            <label class="lbl" for="pbe-upper">
              Uppercase
            </label>
            <input
              id="pbe-upper"
              type="checkbox"
              class="switch"
              checked={look.uppercase}
              onChange={(e) => setDesignLook.uppercase(e.currentTarget.checked)}
            />
          </div>
          <div class="opt-row">
            <label class="lbl" for="pbe-mark">
              Mark color choices
            </label>
            <input
              id="pbe-mark"
              type="checkbox"
              class="switch"
              checked={look.mark}
              onChange={(e) => setDesignLook.mark(e.currentTarget.checked)}
            />
          </div>
          <div class="opt-row">
            <span class="lbl">Stepped settings</span>
            <span class="seg">
              <For
                each={
                  [
                    ['slider', 'Sliders'],
                    ['tape', 'Tape dials'],
                  ] as const
                }
              >
                {([value, label]) => (
                  <button
                    type="button"
                    aria-pressed={look.stepped === value ? 'true' : 'false'}
                    onClick={() => setDesignLook.stepped(value)}
                  >
                    {label}
                  </button>
                )}
              </For>
            </span>
          </div>
        </Show>
      </>
    );
  };

  return (
    <SiteFrame>
      <main class="feature-page playback-page">
        <LookStyles />
        <PlaybackDemo
          title="Fujimod Playback + Editor"
          intro={() => (
            <>
              The playback prototype with the custom settings editor as its RAW conversion. On a RAW
              frame or burst, press <kbd>Q</kbd> and choose <em>RAW CONVERSION</em>: the editor
              opens on those frames with the recipe they were shot with. <em>CREATE JPEG</em> adds
              the developed JPEG to playback; <kbd>DISP/BACK</kbd> or <kbd>▶</kbd> returns. One look
              styles both: pick it under Display.
            </>
          )}
          attach={attach}
          lookClass={pageLookClass}
          screenClass={() => (chosen().family === 'editor' ? 'fm-screen pb-m' : '')}
          lookRow={lookRow}
          hints={() => (editor() ? { labels: EDITOR_HINTS, key: editorHintKey } : null)}
          overlay={(scale) => (
            <Show when={editor()}>
              {(s) => (
                <div
                  ref={(el) => (editorBox = el)}
                  class={`pbe-editor${closing() ? ' closing' : ''}`}
                  style={{ transform: `scale(${scale()})` }}
                >
                  {/* His page's frame around the editor: its base type and button styles. */}
                  <div
                    class={`design-frame pbe-frame font-sans text-[15px] text-[#ddd]${chosen().family === 'playback' ? ' pbe-pb' : ''}`}
                  >
                    <CameraScreen>
                      <UnifiedEditor
                        s={s()}
                        set={update}
                        rowNames={chosen().family === 'playback'}
                        hintBar={chosen().family === 'playback'}
                      />
                    </CameraScreen>
                  </div>
                </div>
              )}
            </Show>
          )}
        />
      </main>
    </SiteFrame>
  );
}
