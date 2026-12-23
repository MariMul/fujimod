import type { SdCardFile, PatchFirmware } from '../../patch/catalog';
import type { Firmware } from '../../catalog';
import {
  sdBootV2FirstInstallManifest,
  sdBootV2FirstInstallState,
  sdBootV2Firmware,
  sdBootV2ReleaseTag,
  sdBootV2SystemFolder,
  storeName,
  type SdBootV2Release,
} from '../../ota/release';

/** A camera the release supports, as offered in the download checklist. */
export interface CardCamera {
  /** Release identity, such as `X70-110`. */
  id: string;
  model: string;
  version: string;
  processor: string;
  /** The mods built into this camera's release. */
  mods: readonly string[];
  /** Fujifilm's page for the camera's latest stock firmware. */
  download_url: string;
}

/** Processor generations whose SD boot files the card documents. */
export interface SdBootV2Processor {
  name: string;
  /** Second-stage loader for processor-scoped root files. */
  stage2?: string;
  /** Root files shared by every body of this processor. */
  shared?: readonly string[];
  /** Root files scoped to one body's catalog firmware id. */
  scoped?: readonly string[];
  /** The root file BOOT SETUP → AUTOMATIC starts from the SD card. */
  automatic: string;
  /** The root files to delete to remove FujiMod. */
  remove: readonly string[];
}
const sdBootV2Processors: Record<string, SdBootV2Processor> = {
  'EXR Processor II': {
    name: 'EXR II',
    stage2: 'FM_EXR2.BIN',
    automatic: 'FM_EXR2.BIN',
    remove: ['FFBOOT.BIN', 'FM_EXR2.BIN'],
  },
  'X-Processor Pro': {
    name: 'X-Processor Pro',
    shared: ['FFBOOT.BIN', 'FFAUTO.BIN'],
    scoped: ['FFSYS.BIN'],
    automatic: 'FFAUTO.BIN',
    remove: ['FFBOOT.BIN', 'FFAUTO.BIN', 'FFSYS.BIN'],
  },
};
export function sdBootV2For(processor: string): SdBootV2Processor | undefined {
  return sdBootV2Processors[processor];
}

function sharedBootFileNames(boot: SdBootV2Processor) {
  return boot.shared ?? ['FFBOOT.BIN', 'FFSYS.BIN', ...(boot.stage2 ? [boot.stage2] : [])];
}

function scopedBootFileNames(boot: SdBootV2Processor) {
  return boot.scoped ?? [];
}

function sharedBootFilesFor(card: readonly SdCardFile[], processor: string) {
  const boot = sdBootV2For(processor);
  if (!boot) return card.filter((file) => file.processor === processor);
  const sharedNames = new Set(sharedBootFileNames(boot));
  const scopedNames = new Set(scopedBootFileNames(boot));
  return card.filter(
    (file) =>
      file.processor === processor &&
      file.firmware === undefined &&
      (!scopedNames.size || sharedNames.has(file.path)),
  );
}

/** The root files of a camera's processor: shared processor files plus any firmware-scoped ones. */
function bootFilesFor(card: readonly SdCardFile[], processor: string, firmware?: string) {
  const boot = sdBootV2For(processor);
  const shared = sharedBootFilesFor(card, processor);
  if (!boot) return shared;
  const scopedNames = new Set(scopedBootFileNames(boot));
  if (!scopedNames.size || firmware === undefined) return shared;
  const scoped = card.filter(
    (file) =>
      file.firmware?.toUpperCase() === firmware.toUpperCase() &&
      file.card === undefined &&
      scopedNames.has(file.path),
  );
  return [...shared, ...scoped];
}

function bootFileNames(boot: SdBootV2Processor) {
  return [...sharedBootFileNames(boot), ...scopedBootFileNames(boot)];
}

/** Every release camera whose processor has complete SD boot files, most mods first. */
export function releaseCameras(
  firmwares: readonly PatchFirmware[],
  catalog: readonly Firmware[],
  card: readonly SdCardFile[],
): CardCamera[] {
  return firmwares
    .flatMap((entry) => {
      const processor = catalog.find((known) => known.sha256 === entry.sha256)?.processor;
      return processor &&
        sdBootV2For(processor) &&
        !sdBootV2Files(card, processor, entry.id).missing.length
        ? [
            {
              id: sdBootV2Firmware(entry.id),
              model: entry.model,
              version: entry.version,
              processor,
              mods: entry.mods,
              download_url: entry.download_url,
            },
          ]
        : [];
    })
    .sort((a, b) => b.mods.length - a.mods.length || a.model.localeCompare(b.model));
}

/** Root files written for one camera: the release's files, and the documented names it lacks. */
export function sdBootV2Files(card: readonly SdCardFile[], processor: string, firmware?: string) {
  const boot = sdBootV2For(processor);
  const files = bootFilesFor(card, processor, firmware);
  if (!boot) return { files, missing: [] };
  const names = bootFileNames(boot);
  return {
    files,
    missing: names.filter((name) => !files.some((file) => file.path === name)),
  };
}

/** Cameras whose root files would replace files another chosen camera needs. */
export function conflicting(
  cameras: readonly CardCamera[],
  chosen: readonly CardCamera[],
  card: readonly SdCardFile[],
) {
  const folders = new Map(chosen.map(({ id }) => [sdBootV2SystemFolder(id), id]));
  const scopedOwners = new Map(
    chosen
      .filter(({ processor }) => !!sdBootV2For(processor)?.scoped?.length)
      .map(({ processor, id }) => [processor, id]),
  );
  const required = new Map<string, string>();
  for (const camera of chosen)
    for (const file of bootFilesFor(card, camera.processor, camera.id))
      required.set(file.path, file.sha256);
  return new Set(
    cameras
      .filter((camera) => {
        const owner = folders.get(sdBootV2SystemFolder(camera.id));
        const scopedOwner = scopedOwners.get(camera.processor);
        return (
          (owner !== undefined && owner !== camera.id) ||
          (scopedOwner !== undefined && scopedOwner !== camera.id) ||
          bootFilesFor(card, camera.processor, camera.id).some(
            (file) => required.has(file.path) && required.get(file.path) !== file.sha256,
          )
        );
      })
      .map((camera) => camera.id),
  );
}

/** Optional card folders and the mod that reads them; other folders are always offered. */
const folderMods: Readonly<Record<string, string>> = {
  RECIPES: 'recipes',
  FILMS: 'card-films',
  LUTS: 'lut-live-preview',
};

/** The recipe catalog distributed with this release. */
export function recipeCatalog(files: readonly SdCardFile[] = []) {
  return files.filter((file) => file.path.startsWith('FUJIMOD/RECIPES/'));
}

/** Whether an optional card file is useful to any of the cameras, by the mod that reads its folder. */
export function offered(file: SdCardFile, cameras: readonly CardCamera[]) {
  const mod = folderMods[file.path.split('/')[1] ?? ''];
  return !mod || cameras.some((camera) => camera.mods.includes(mod));
}

/** One file of the download and where its bytes come from. */
export type PlannedFile = { path: string } & (
  | { from: 'release'; asset: string; releaseTag?: string; sha256: string; bytes: number }
  | { from: 'store'; name: string; releaseTag?: string; sha256: string; bytes: number }
  | { from: 'data'; data: Uint8Array }
);

export interface CardPlanInput {
  cameras: readonly CardCamera[];
  card: readonly SdCardFile[];
  releases: ReadonlyMap<string, SdBootV2Release>;
  firmwareTags?: Record<string, string>;
  /**
   * The release each processor's boot files come from (`LoadedRelease.processorTags`). Required, so
   * no caller silently takes files of an older release from the current one.
   */
  processorTags: Record<string, string> | undefined;
  /** Optional card files the user unchecked. */
  excluded: ReadonlySet<string>;
}

const json = (value: unknown) => new TextEncoder().encode(`${JSON.stringify(value, null, 2)}\n`);

/** The download's files, or why it cannot be made. */
export function sdBootV2Plan(input: CardPlanInput): { files: PlannedFile[]; problems: string[] } {
  const files: PlannedFile[] = [],
    problems: string[] = [];
  const releaseFile = (file: SdCardFile): PlannedFile => {
    const releaseTag =
      file.firmware !== undefined
        ? input.firmwareTags?.[file.firmware]
        : file.processor !== undefined
          ? input.processorTags?.[file.processor]
          : undefined;
    return { ...file, from: 'release', ...(releaseTag === undefined ? {} : { releaseTag }) };
  };
  if (!input.cameras.length) return { files, problems: ['Choose a camera.'] };
  const rootFiles = new Map<string, string>();
  const scopedOwners = new Map<string, string>();
  const incomplete = new Set<string>();
  for (const { id, processor } of input.cameras) {
    const boot = sdBootV2For(processor);
    if (!boot) continue;
    if (boot.scoped?.length) {
      const owner = scopedOwners.get(processor) ?? id;
      if (owner !== id) {
        problems.push(`Choose one ${processor} camera per SD card.`);
        continue;
      }
      scopedOwners.set(processor, id);
    }
    const root = sdBootV2Files(input.card, processor, id);
    if (root.missing.length && !incomplete.has(processor)) {
      incomplete.add(processor);
      problems.push(`This release has no ${root.missing.join(', ')} for ${processor} cameras.`);
    }
    for (const file of root.files) {
      const added = rootFiles.get(file.path);
      if (added === undefined) {
        rootFiles.set(file.path, file.sha256);
        files.push(releaseFile(file));
      } else if (added !== file.sha256)
        problems.push(`The chosen cameras need different ${file.path} files.`);
    }
  }
  for (const file of input.card)
    if (
      file.processor === undefined &&
      file.firmware === undefined &&
      !input.excluded.has(file.path) &&
      offered(file, input.cameras)
    )
      files.push(releaseFile(file));
  const folders = new Set<string>();
  const store = new Map<string, PlannedFile>();
  for (const camera of input.cameras) {
    const release = input.releases.get(camera.id);
    if (!release || release.firmware !== camera.id) {
      problems.push(`The ${camera.model} release files are unavailable.`);
      continue;
    }
    const system = `FUJIMOD/SYSTEM/${sdBootV2SystemFolder(camera.id)}`;
    if (folders.has(system)) {
      problems.push(`Choose one firmware version for ${camera.model}.`);
      continue;
    }
    folders.add(system);
    files.push(
      { path: `${system}/A.JSN`, from: 'data', data: json(sdBootV2FirstInstallManifest(release)) },
      { path: `${system}/STATE.JSN`, from: 'data', data: json(sdBootV2FirstInstallState()) },
    );
    const releaseTag = sdBootV2ReleaseTag(input.firmwareTags, camera.id);
    for (const file of Object.values(release.fs)) {
      const name = storeName(file.sha256);
      store.set(name, {
        path: `FUJIMOD/SYSTEM/STORE/${name}`,
        from: 'store',
        name,
        ...(releaseTag === undefined ? {} : { releaseTag }),
        sha256: file.sha256,
        bytes: file.size,
      });
    }
  }
  files.push(...store.values());
  return { files, problems };
}
