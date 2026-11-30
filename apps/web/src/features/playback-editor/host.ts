/* The custom settings editor opened from playback: which keys it takes, when
   it hands the screen back, and what it starts with and returns. */
import type { CameraKey } from '../../design/screen';
import {
  createInitialState,
  press,
  type RawFrame,
  type UnifiedState,
} from '../../docs/design/custom-settings-editor/model';
import { photoUrl } from '../playback/icons';
import { recipeOf, type RecipeLook } from '../playback/recipes';
import type { HintMap, HintSlotId, KeyCode, Photo } from '../playback/types';

/** Playback's keys the editor takes. The front dial, PUSH, AE-L, AF-L and ERASE do nothing there. */
export const EDITOR_KEYS: Readonly<Partial<Record<KeyCode, CameraKey>>> = {
  up: 'up',
  down: 'down',
  left: 'left',
  right: 'right',
  ok: 'ok',
  back: 'back',
  rl: 'dial-',
  rr: 'dial+',
  q: 'q',
  fn: 'fn',
};

/** The hint grid while the editor is open. */
export const EDITOR_HINTS: HintMap = {
  lr: 'Move',
  ud: 'Move',
  ok: 'Select',
  disp: 'Back / exit',
  rd: 'Adjust',
  q: 'Compare A|B',
  fn: 'Film only',
};

const HINT_KEYS: Readonly<Partial<Record<HintSlotId, KeyCode>>> = {
  lr: 'right',
  ud: 'down',
  ok: 'ok',
  disp: 'back',
  rd: 'rr',
  q: 'q',
  fn: 'fn',
};

/** The key a hint slot presses while the editor is open. */
export function editorHintKey(id: HintSlotId): KeyCode {
  return HINT_KEYS[id] ?? 'back';
}

/** A playback frame as a RAW file in the editor's strip: the whole picture. */
export function rawFrame(p: Photo): RawFrame {
  return {
    name: `DSCF${String(p.no).padStart(4, '0')}.RAF`,
    info: `${p.f.replace(/^F/, 'f/')} · ${p.ss} · ${p.iso}`,
    zoom: 1,
    x: 0.5,
    y: 0.5,
    src: photoUrl(p) ?? undefined,
  };
}

/** The editor in RAW CONVERSION on `frames`, at `start`, with the recipe `start` was taken with. */
export function openEditor(frames: readonly Photo[], start: Photo): UnifiedState {
  const look = recipeOf(start);
  return createInitialState({
    mode: 'raw',
    raws: frames.map(rawFrame),
    crop: Math.max(1, frames.indexOf(start) + 1),
    focus: { kind: 'raw', item: 'strip' },
    scrollTo: 'raw',
    filmId: look.filmId,
    savedFilmId: look.filmId,
    recipe: { ...look.values },
    savedRecipe: { ...look.values },
    recipeName: look.name,
    recipeAuthor: look.author,
    slot: start.c || 'C1',
  });
}

/** A playback key in the editor: its next state, or `exit` when the screen goes back to
 * playback. PLAY always exits; DISP/BACK exits when the editor has nothing left to close. */
export function editorKey(s: UnifiedState, k: KeyCode): { next: UnifiedState; exit: boolean } {
  if (k === 'play') return { next: s, exit: true };
  const key = EDITOR_KEYS[k];
  if (!key) return { next: s, exit: false };
  const next = press(s, key);
  return { next, exit: key === 'back' && next === s };
}

/** The strip frame (1-based) CREATE JPEG just made, or 0. */
export function createdFrame(prev: UnifiedState, next: UnifiedState): number {
  return next.created > 0 && next.created !== prev.created ? next.created : 0;
}

/** The recipe the editor holds, as a converted JPEG keeps it. */
export function lookOf(s: UnifiedState): RecipeLook {
  return {
    name: s.recipeName,
    author: s.recipeAuthor,
    filmId: s.filmId,
    values: { ...s.recipe },
  };
}
