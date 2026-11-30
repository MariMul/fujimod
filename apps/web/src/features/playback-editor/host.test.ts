import { expect, test } from 'vite-plus/test';
import { filmName, recipeOf, recipeRows } from '../playback/recipes';
import { PlaybackEngine } from '../playback/engine';
import { createdFrame, editorHintKey, editorKey, lookOf, openEditor, rawFrame } from './host';

const otterBurst = (engine: PlaybackEngine) => {
  const group = engine.groups.find((g) => g.frames.some((f) => f.img === 'ot1'));
  if (!group) throw Error('No otter burst on the sample card');
  return group;
};

test('the editor opens on the frame, its burst and the recipe it was taken with', () => {
  const engine = new PlaybackEngine(96);
  const frames = otterBurst(engine).frames;
  const start = frames[2];
  const s = openEditor(frames, start);
  expect(s.mode).toBe('raw');
  expect(s.raws.map((r) => r.name)).toEqual(
    frames.map((f) => `DSCF${String(f.no).padStart(4, '0')}.RAF`),
  );
  expect(s.crop).toBe(3);
  expect(s.raws[2].src).toBe(`/features/playback/img/${start.img}.webp`);
  const look = recipeOf(start);
  expect(s.recipeName).toBe(look.name);
  expect(s.filmId).toBe(look.filmId);
  expect(s.recipe).toEqual(look.values);
  expect(s.slot).toBe(start.c);
});

test('playback keys drive the editor; BACK leaves once nothing is left to close, PLAY at once', () => {
  const engine = new PlaybackEngine(96);
  const frames = otterBurst(engine).frames;
  let s = openEditor(frames, frames[0]);

  const right = editorKey(s, 'right');
  expect(right.exit).toBe(false);
  expect(right.next.crop).toBe(2);
  s = right.next;

  for (const k of ['afl', 'ael', 'erase', 'fl', 'fr', 'rp'] as const) {
    expect(editorKey(s, k)).toEqual({ next: s, exit: false });
  }
  expect(editorKey(s, 'play').exit).toBe(true);

  // BACK first moves the focus out to the rail, then hands the screen back.
  const first = editorKey(s, 'back');
  expect(first.exit).toBe(false);
  expect(first.next.focus).toEqual({ kind: 'rail', id: 'raw' });
  expect(editorKey(first.next, 'back').exit).toBe(true);

  expect(editorHintKey('rd')).toBe('rr');
  expect(editorHintKey('disp')).toBe('back');
});

test('CREATE JPEG is noticed once, for its strip frame', () => {
  const engine = new PlaybackEngine(96);
  const frames = otterBurst(engine).frames;
  const s = openEditor(frames, frames[1]);
  const focused = editorKey(s, 'ok').next;
  const created = editorKey(focused, 'ok').next;
  expect(createdFrame(focused, created)).toBe(2);
  expect(createdFrame(created, editorKey(created, 'ok').next)).toBe(0);
  expect(lookOf(created).name).toBe(recipeOf(frames[1]).name);
});

test('converted JPEGs follow their source burst, numbered next, and show their recipe', () => {
  const engine = new PlaybackEngine(96);
  const group = otterBurst(engine);
  const source = group.frames[1];
  const look = { ...recipeOf(source), name: 'My Kodachrome', filmId: 'velvia' };
  const before = engine.photos.length;
  const last = Math.max(...engine.photos.map((p) => p.no));
  const made = engine.addConverted(source, [{ source, src: 'data:image/jpeg;base64,', look }]);
  expect(engine.photos.length).toBe(before + 1);
  expect(made?.no).toBe(last + 1);
  const lastFrame = group.frames[group.frames.length - 1];
  expect(engine.photos[engine.photos.indexOf(lastFrame) + 1]).toBe(made);
  expect(made?.group).toBeNull();
  expect(made?.raw).toBe(false);
  expect(engine.st.photo).toBe(made);
  expect(made && recipeRows(recipeOf(made))[0]).toEqual(['FILM', filmName('velvia')]);
});

test('every sample photo has a recipe the editor knows', () => {
  const engine = new PlaybackEngine(96);
  const films = new Set(['provia', 'velvia', 'astia', 'classic-chrome', 'acros']);
  for (const p of engine.photos) {
    const r = recipeOf(p);
    expect(films.has(r.filmId), `${p.no} ${p.recipe}`).toBe(true);
    expect(
      recipeRows(r).every(([, value]) => value !== ''),
      `${p.no} ${p.recipe}`,
    ).toBe(true);
  }
  expect(rawFrame(engine.photos[0]).info).toMatch(/^f\/[\d.]+ · .+ · ISO \d+$/);
});

test('a setting changed in the editor is the recipe the JPEG keeps', () => {
  const engine = new PlaybackEngine(96);
  const frames = otterBurst(engine).frames;
  let s = openEditor(frames, frames[0]);
  for (let i = 0; i < 40 && s.focus.kind !== 'setting'; i++) s = editorKey(s, 'down').next;
  expect(s.focus.kind).toBe('setting');
  const id = s.focus.kind === 'setting' ? s.focus.id : '';
  const before = s.recipe[id];
  s = editorKey(s, 'rr').next;
  expect(s.recipe[id]).not.toBe(before);
  expect(lookOf(s).values[id]).toBe(s.recipe[id]);
});
