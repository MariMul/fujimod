/* The sample card's recipes as the custom settings editor's values: the one
   table the playback info page and the editor both read. */
import {
  CLARITY_STEPS,
  LEVELS,
  NEUTRAL_RECIPE,
  NR_LEVELS,
  RECIPE_SETTINGS,
  initialFilmCatalog,
  settingValueName,
  type RecipeValues,
} from '../../docs/design/custom-settings-editor/model';
import type { Photo } from './types';

/** A recipe: its name and author, the editor's film and its setting values. */
export interface RecipeLook {
  readonly name: string;
  readonly author: string;
  /** The editor's film catalog id. */
  readonly filmId: string;
  readonly values: RecipeValues;
}

type Step = number | string;

const choice = (id: string, name: string): number => {
  const setting = RECIPE_SETTINGS.find((s) => s.id === id);
  if (!setting || setting.kind !== 'choice') throw Error(`No choice setting ${id}`);
  const index = setting.choices.findIndex((c) => c.name === name);
  if (index < 0) throw Error(`No ${id} choice ${name}`);
  return index;
};
const step = (steps: readonly Step[], value: Step): number => {
  const index = steps.indexOf(value);
  if (index < 0) throw Error(`No step ${value}`);
  return index;
};

/** Values as a recipe card writes them; anything not named is the film's neutral value. */
interface Card {
  dr?: string;
  priority?: string;
  highlight?: number;
  shadow?: number;
  wb?: string;
  shift?: readonly [number, number];
  color?: number;
  chrome?: string;
  fxblue?: string;
  sharp?: number;
  clarity?: number;
  nr?: Step;
  grain?: string;
  grainSize?: string;
}

function values(card: Card): RecipeValues {
  const v: RecipeValues = { ...NEUTRAL_RECIPE };
  if (card.dr) v.dr = choice('dr', card.dr);
  if (card.priority) v.priority = choice('priority', card.priority);
  if (card.highlight !== undefined) v.highlight = step(LEVELS, card.highlight);
  if (card.shadow !== undefined) v.shadow = step(LEVELS, card.shadow);
  if (card.wb) v.wb = choice('wb', card.wb);
  if (card.shift) [v.shiftR, v.shiftB] = card.shift;
  if (card.color !== undefined) v.color = step(LEVELS, card.color);
  if (card.chrome) v.chrome = choice('chrome', card.chrome);
  if (card.fxblue) v.fxblue = choice('fxblue', card.fxblue);
  if (card.sharp !== undefined) v.sharp = step(LEVELS, card.sharp);
  if (card.clarity !== undefined) v.clarity = step(CLARITY_STEPS, card.clarity);
  if (card.nr !== undefined) v.nr = step(NR_LEVELS, card.nr);
  if (card.grain) v.grain = choice('grain', card.grain);
  if (card.grainSize) v.grainSize = choice('grainSize', card.grainSize);
  return v;
}

const look = (name: string, filmId: string, card: Card, author = 'Fuji X Weekly'): RecipeLook => ({
  name,
  author,
  filmId,
  values: values(card),
});

/** The sample card's custom recipes, in the spirit of their published namesakes. */
export const RECIPES: readonly RecipeLook[] = [
  look('Kodachrome 64', 'classic-chrome', {
    dr: 'DR200',
    highlight: 0,
    shadow: 1,
    wb: 'FINE',
    shift: [2, -5],
    color: 2,
    chrome: 'STRONG',
    sharp: 1,
    clarity: 1,
    nr: -2,
    grain: 'WEAK',
    grainSize: 'SMALL',
  }),
  look('Nostalgic Neg.', 'classic-chrome', {
    dr: 'DR400',
    highlight: -1,
    shadow: -1,
    wb: 'AUTO',
    shift: [3, -4],
    color: 2,
    chrome: 'WEAK',
    sharp: -1,
    nr: -2,
    grain: 'WEAK',
    grainSize: 'LARGE',
  }),
  look('Portra 400', 'classic-chrome', {
    dr: 'DR400',
    highlight: -1,
    shadow: -1,
    wb: 'FINE',
    shift: [2, -4],
    color: 2,
    chrome: 'STRONG',
    fxblue: 'WEAK',
    sharp: -1,
    nr: -2,
    grain: 'STRONG',
    grainSize: 'SMALL',
  }),
  look('Velvia Sunset', 'velvia', {
    dr: 'DR200',
    highlight: 1,
    shadow: 1,
    wb: 'SHADE',
    shift: [2, -2],
    color: 1,
    chrome: 'STRONG',
    fxblue: 'STRONG',
    sharp: 0,
    nr: -1,
  }),
  look('Night Neutral', 'provia', {
    dr: 'DR100',
    highlight: -1,
    shadow: 0,
    wb: 'INCANDESCENT LIGHT',
    shift: [1, 1],
    color: 0,
    sharp: 0,
    nr: 1,
  }),
  look('Tri-X 400', 'acros', {
    dr: 'DR400',
    highlight: 1,
    shadow: 2,
    sharp: 1,
    nr: -2,
    grain: 'STRONG',
    grainSize: 'LARGE',
  }),
];

/** A photo without a custom recipe: its film, neutral, named after the film. */
const STOCK: Record<Photo['film'], string> = {
  'CLASSIC CHROME': 'classic-chrome',
  PROVIA: 'provia',
  VELVIA: 'velvia',
  ACROS: 'acros',
};

/** The recipe a photo was taken with. */
export function recipeOf(p: Pick<Photo, 'recipe' | 'film' | 'look'>): RecipeLook {
  if (p.look) return p.look;
  const named = RECIPES.find((r) => r.name === p.recipe);
  if (named) return named;
  return { name: p.recipe, author: '', filmId: STOCK[p.film], values: { ...NEUTRAL_RECIPE } };
}

const FILM_NAMES = new Map(initialFilmCatalog().map((f) => [f.id, f.name]));

/** The editor's name for a film id. */
export function filmName(filmId: string): string {
  return FILM_NAMES.get(filmId) ?? filmId.toUpperCase();
}

const named = (id: string, v: RecipeValues): string => {
  const setting = RECIPE_SETTINGS.find((s) => s.id === id);
  return setting ? settingValueName(setting, v) : '';
};
const signed = (n: number): string => (n > 0 ? `+${n}` : `${n}`);

/** The info page's RECIPE rows for a recipe. */
export function recipeRows(r: RecipeLook): (readonly [string, string])[] {
  const v = r.values;
  const grain = named('grain', v);
  return [
    ['FILM', filmName(r.filmId)],
    ['GRAIN', grain === 'OFF' ? 'OFF' : `${grain} · ${named('grainSize', v)}`],
    ['DR', named('dr', v)],
    ['WB', named('wb', v)],
    ['WB SHIFT', v.shiftR || v.shiftB ? `R${signed(v.shiftR)} B${signed(v.shiftB)}` : '0'],
    ['COLOR', named('color', v)],
    ['HIGHLIGHT', named('highlight', v)],
    ['SHADOW', named('shadow', v)],
    ['SHARP', named('sharp', v)],
    ['NR', named('nr', v)],
    ['CHROME FX', named('chrome', v)],
    ['CLARITY', named('clarity', v)],
  ];
}
