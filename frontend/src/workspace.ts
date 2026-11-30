import { isTauri } from './tauri-dialog';
import { isWebBackend, webFs } from './web-fs';
import { restoredRepo, trashEntry, trashFileName, type TrashEntry, type TrashItem } from './recycle-bin';

// A backend that can read/write the workspace exists in the desktop app (Tauri
// fs) and in the web edition (HTTP fs via duckle-runner). Browser dev with no
// server has neither, so file ops stay inert there.
export function hasBackend(): boolean {
    return isTauri() || isWebBackend();
}

const WORKSPACE_PATH_KEY = 'duckle:workspace-path';

// Workspace v1 (single file, everything in one blob). Kept for the
// migration path.
const V1_FILE = 'workspace.json';
// Workspace v2 (this commit).
const METADATA_FILE = 'duckle.json';
const REPOSITORY_FILE = 'repository.json';
const PIPELINES_DIR = 'pipelines';
const CONTEXTS_DIR = 'contexts';
const ROUTINES_DIR = 'routines';
const DOCS_DIR = 'docs';
const DIVES_DIR = 'dives';
const DASHBOARDS_DIR = 'dashboards';

const PAYLOAD_DIR_BY_TYPE: Record<string, string> = {
    pipeline: PIPELINES_DIR,
    context: CONTEXTS_DIR,
    routine: ROUTINES_DIR,
    doc: DOCS_DIR,
    dive: DIVES_DIR,
    dashboard: DASHBOARDS_DIR,
};

/** A saved connection from the workspace's connection store, decrypted. */
export type StoredConnection = {
    id: string;
    name: string;
    kind: string;
    payload: Record<string, unknown>;
    createdAt?: string;
    updatedAt?: string;
};

// Saved connections live in the workspace's connection store
// (`.duckle/connections.duckdb`), behind these commands, not in
// `connections/*.json` and `repository.json`. The backend encrypts a
// connection's secrets before storing it; a save that fails throws, so the
// editor keeps the item changed and retries rather than losing it.
export async function listStoredConnections(workspace: string): Promise<StoredConnection[]> {
    if (!hasBackend()) return [];
    try {
        const { invoke } = await import('@tauri-apps/api/core');
        const list = await invoke<StoredConnection[] | null>('connection_store_list', { workspace });
        return Array.isArray(list) ? list : [];
    } catch (err) {
        // A role that may not see credentials, or a store that cannot be read:
        // the workspace still opens, without saved connections.
        console.warn('connection_store_list failed', err);
        return [];
    }
}

export async function saveStoredConnection(
    workspace: string,
    id: string,
    name: string,
    payload: unknown,
): Promise<void> {
    const { invoke } = await import('@tauri-apps/api/core');
    // `true` only: the web shim answers a command the server lacks with null.
    const saved = await invoke<unknown>('connection_store_save', { workspace, id, name, payload });
    if (saved !== true) throw new Error('connection_store_save is not available on this backend');
}

export async function deleteStoredConnection(workspace: string, id: string): Promise<void> {
    const { invoke } = await import('@tauri-apps/api/core');
    await invoke('connection_store_delete', { workspace, id });
}

/** Connections as the repo items the editor's pickers read. */
function connectionItems(list: StoredConnection[]): Array<Record<string, unknown>> {
    return list.map(c => ({ id: c.id, name: c.name, type: 'connection', parentId: 'connections', payload: c.payload }));
}

export type WorkspaceState = {
    version: number;
    engine?: string;
    pipelineData?: Record<string, unknown>;
    repo?: unknown[];
    jobs?: unknown[];
    activeJobId?: string;
    // Paths of per-item files (contexts, connections, pipelines) that failed
    // to parse. The rest of the workspace still loaded; these are reported so
    // the UI can warn instead of failing silently.
    corruptFiles?: string[];
};

/**
 * Thrown when a workspace file exists but contains invalid JSON (e.g. it was
 * hand-edited outside the app). Carries the offending file path so the UI can
 * tell the user exactly what to fix or restore, rather than silently showing
 * an empty workspace.
 */
export class WorkspaceLoadError extends Error {
    constructor(
        public readonly file: string,
        public readonly reason: string,
    ) {
        super(`Invalid JSON in ${file}: ${reason}`);
        this.name = 'WorkspaceLoadError';
    }
}

export function isInTauri(): boolean {
    return isTauri();
}

export function getWorkspacePath(): string | null {
    try {
        return localStorage.getItem(WORKSPACE_PATH_KEY);
    } catch {
        return null;
    }
}

export function setWorkspacePath(path: string): void {
    try {
        localStorage.setItem(WORKSPACE_PATH_KEY, path);
    } catch {
        /* ignore */
    }
}

export function clearWorkspacePath(): void {
    try {
        localStorage.removeItem(WORKSPACE_PATH_KEY);
    } catch {
        /* ignore */
    }
}

function joinPath(dir: string, ...parts: string[]): string {
    const sep = dir.includes('\\') && !dir.includes('/') ? '\\' : '/';
    return [dir.replace(/[/\\]+$/, ''), ...parts].join(sep);
}

export async function pickWorkspaceDirectory(): Promise<string | null> {
    if (!isTauri()) return null;
    try {
        const { open } = await import('@tauri-apps/plugin-dialog');
        const result = await open({
            directory: true,
            multiple: false,
            title: 'Choose Otter ETL agent workspace folder',
        });
        return typeof result === 'string' ? result : null;
    } catch (err) {
        console.error('Workspace picker failed', err);
        return null;
    }
}

type FsLib = typeof import('@tauri-apps/plugin-fs');

async function fs(): Promise<FsLib> {
    // Desktop -> the native fs plugin; web edition -> the HTTP fs shim. The web
    // shim implements the subset of the plugin that this module uses.
    if (!isTauri()) {
        return webFs as unknown as FsLib;
    }
    return await import('@tauri-apps/plugin-fs');
}

async function ensureDir(path: string): Promise<void> {
    const { exists, mkdir } = await fs();
    if (!(await exists(path))) {
        await mkdir(path, { recursive: true });
    }
}

async function writeJson(path: string, value: unknown): Promise<void> {
    const { writeTextFile } = await fs();
    await writeTextFile(path, JSON.stringify(value, null, 2));
}

async function readJsonIfExists<T = unknown>(path: string): Promise<T | null> {
    const { exists, readTextFile } = await fs();
    if (!(await exists(path))) return null;
    const content = await readTextFile(path);
    try {
        return JSON.parse(content) as T;
    } catch (err) {
        // A present-but-unparseable file is a corruption, not an absence. Make
        // it distinguishable so callers can skip-and-report (per item) or
        // surface a hard error (critical files), never treat it as "empty".
        throw new WorkspaceLoadError(path, err instanceof Error ? err.message : String(err));
    }
}

async function readDirEntries(path: string): Promise<string[]> {
    try {
        const { exists, readDir } = await fs();
        if (!(await exists(path))) return [];
        const entries = await readDir(path);
        return entries
            .filter(e => e.isFile && e.name.endsWith('.json'))
            .map(e => e.name);
    } catch {
        return [];
    }
}

// ---- Load (with migration) ---------------------------------------------

/**
 * Load the workspace from disk. Reads the v2 multi-file layout if it
 * exists; otherwise tries to migrate a v1 workspace.json on the fly.
 * Returns `null` only if there's nothing to load (fresh workspace) or
 * we're running in browser mode.
 */
export async function loadWorkspace(path: string): Promise<WorkspaceState | null> {
    if (!hasBackend()) return null;
    try {
        const v2 = await loadV2(path);
        if (v2) return v2;
        const v1 = await loadAndMigrateV1(path);
        if (v1) return v1;
        return null;
    } catch (err) {
        // A structural file (duckle.json / repository.json) is corrupt: surface
        // it so the caller can show a hard error and, crucially, NOT fall back
        // to a default in-memory state that the auto-save would then write over
        // the still-good files on disk.
        if (err instanceof WorkspaceLoadError) throw err;
        // Any other failure here is a filesystem error (permission denied, an
        // fs-scope rejection, I/O), and it is NOT an absent workspace. Returning
        // null would make it indistinguishable from a fresh folder, and the
        // caller would then keep the bundled starter in memory, mark the
        // workspace ready, and let auto-save write that starter over the real
        // duckle.json and repository.json. Surface it as a load error so the
        // caller stays un-ready and names the file.
        console.error('Failed to load workspace', err);
        throw new WorkspaceLoadError(path, err instanceof Error ? err.message : String(err));
    }
}

async function loadV2(path: string): Promise<WorkspaceState | null> {
    const meta = await readJsonIfExists<{
        version?: number;
        engine?: string;
        jobs?: unknown[];
        activeJobId?: string;
        pipelineData?: Record<string, unknown>;
        repo?: unknown[];
    }>(joinPath(path, METADATA_FILE));
    if (!meta) return null;

    let repo = (await readJsonIfExists<Array<Record<string, unknown>>>(
        joinPath(path, REPOSITORY_FILE),
    )) ?? (meta.repo as Array<Record<string, unknown>> | undefined) ?? [];
    // Connections come from the connection store, whatever repository.json
    // still lists from before.
    repo = [...repo.filter(i => i.type !== 'connection'), ...connectionItems(await listStoredConnections(path))];

    // Per-item files (contexts, connections, pipelines) are loaded
    // independently: a single corrupt one is skipped and reported, never
    // allowed to abort the whole workspace load. (`duckle.json` and
    // `repository.json` above are structural - if those are corrupt the
    // WorkspaceLoadError propagates so the caller can show a hard error.)
    const corruptFiles: string[] = [];

    // Hydrate payloads for each repo item that lives in its own file.
    for (const item of repo) {
        const itype = typeof item.type === 'string' ? item.type : '';
        const dir = PAYLOAD_DIR_BY_TYPE[itype];
        if (!dir || itype === 'pipeline' || itype === 'folder' || itype === 'project') continue;
        const file = joinPath(path, dir, `${item.id}.json`);
        try {
            const payload = await readJsonIfExists(file);
            if (payload !== null) {
                (item as { payload: unknown }).payload = payload;
            }
        } catch (err) {
            if (err instanceof WorkspaceLoadError) corruptFiles.push(err.file);
            else throw err;
        }
    }

    // Load each pipeline file referenced in the repo (and merge inline pipelineData from meta if present).
    const pipelineData: Record<string, unknown> = {
        ...((meta.pipelineData as Record<string, unknown> | undefined) ?? {}),
    };
    for (const item of repo) {
        if (item.type !== 'pipeline') continue;
        const file = joinPath(path, PIPELINES_DIR, `${item.id}.json`);
        try {
            const pipeline = await readJsonIfExists(file);
            if (pipeline) pipelineData[item.id as string] = pipeline;
        } catch (err) {
            if (err instanceof WorkspaceLoadError) corruptFiles.push(err.file);
            else throw err;
        }
    }

    // Auto-register any pipeline files present on disk in `pipelines/` that are
    // missing from repository.json. This is intentional for workspace recovery
    // (e.g. from git merges or rollups where repository.json is partial).
    const diskPipelineFiles = await readDirEntries(joinPath(path, PIPELINES_DIR));
    for (const pfile of diskPipelineFiles) {
        const pid = pfile.replace(/\.json$/i, '');
        if (!pipelineData[pid]) {
            try {
                const pipeline = await readJsonIfExists(joinPath(path, PIPELINES_DIR, pfile));
                if (pipeline) {
                    pipelineData[pid] = pipeline;
                    if (!repo.some(r => r.id === pid)) {
                        repo.push({
                            id: pid,
                            name: pid,
                            type: 'pipeline',
                            parentId: 'pipelines',
                        });
                    }
                }
            } catch (err) {
                if (err instanceof WorkspaceLoadError) corruptFiles.push(err.file);
            }
        }
    }

    // Derive or recover jobs: if meta.jobs is empty, infer from repo / pipelineData
    let jobs = meta.jobs as Array<{ id: string; name?: string; dirty?: boolean }> | undefined;
    if (!jobs || jobs.length === 0) {
        const pipelineItems = repo.filter(i => i.type === 'pipeline');
        if (pipelineItems.length > 0) {
            jobs = pipelineItems.map(i => ({
                id: String(i.id),
                name: (i.name as string) || String(i.id),
                dirty: false,
            }));
        } else {
            const pids = Object.keys(pipelineData);
            if (pids.length > 0) {
                jobs = pids.map(id => ({ id, name: id, dirty: false }));
            }
        }
    }

    // Ensure repo has items if empty but pipelineData exists
    if (repo.length === 0 && Object.keys(pipelineData).length > 0) {
        repo = Object.keys(pipelineData).map(id => ({
            id,
            name: jobs?.find(j => j.id === id)?.name || id,
            type: 'pipeline',
            parentId: 'pipelines',
        }));
    }

    // Determine activeJobId fallback
    let activeJobId = meta.activeJobId;
    if (!activeJobId && jobs && jobs.length > 0) {
        activeJobId = jobs[0].id;
    }

    // Fallback: If duckle.json exists but is minimal/empty (0 jobs & 0 pipelines), check if workspace.json has content
    if ((!jobs || jobs.length === 0) && Object.keys(pipelineData).length === 0) {
        const v1 = await readJsonIfExists<WorkspaceState>(joinPath(path, V1_FILE));
        if (v1 && ((v1.jobs && v1.jobs.length > 0) || (v1.pipelineData && Object.keys(v1.pipelineData).length > 0))) {
            return {
                version: meta.version ?? 2,
                engine: meta.engine ?? v1.engine,
                jobs: v1.jobs ?? jobs,
                activeJobId: meta.activeJobId ?? v1.activeJobId,
                repo: (v1.repo as Array<Record<string, unknown>>) ?? repo,
                pipelineData: (v1.pipelineData as Record<string, unknown>) ?? pipelineData,
                corruptFiles: corruptFiles.length ? corruptFiles : undefined,
            };
        }
    }

    return {
        version: meta.version ?? 2,
        engine: meta.engine,
        jobs,
        activeJobId,
        repo,
        pipelineData,
        corruptFiles: corruptFiles.length ? corruptFiles : undefined,
    };
}

async function loadAndMigrateV1(path: string): Promise<WorkspaceState | null> {
    const v1Path = joinPath(path, V1_FILE);
    const v1 = await readJsonIfExists<WorkspaceState>(v1Path);
    if (!v1) return null;
    // Write v2 files alongside; archive v1.
    try {
        await saveAll(path, v1);
        const { writeTextFile, exists, remove } = await fs();
        const backup = joinPath(path, `${V1_FILE}.v1.bak`);
        await writeTextFile(backup, JSON.stringify(v1, null, 2));
        // saveAll's callees swallow their own errors, so verify the v2 files
        // actually landed before deleting v1.json - otherwise a partial write
        // would orphan the data (loadV2 reads duckle.json + repository.json,
        // not the .bak), leaving the workspace looking empty.
        const metaOk = (await readJsonIfExists(joinPath(path, METADATA_FILE))) !== null;
        const repoOk = (await readJsonIfExists(joinPath(path, REPOSITORY_FILE))) !== null;
        if (metaOk && repoOk) {
            if (await exists(v1Path)) {
                try {
                    await remove(v1Path);
                } catch {
                    /* leave it if we can't remove */
                }
            }
            console.info('Migrated workspace from v1 -> v2');
        } else {
            console.warn('Migration incomplete (v2 files missing); kept workspace.json');
        }
    } catch (err) {
        console.warn('Migration failed; loading v1 in-memory only', err);
    }
    return v1;
}

// ---- Save (granular) ---------------------------------------------------

/**
 * Write the metadata file only - cheap; safe to call on every change.
 */
export async function saveMetadata(
    path: string,
    metadata: { engine?: string; jobs?: unknown; activeJobId?: string },
): Promise<boolean> {
    if (!hasBackend()) return true;
    try {
        await ensureDir(path);
        await writeJson(joinPath(path, METADATA_FILE), {
            version: 2,
            ...metadata,
        });
        return true;
    } catch (err) {
        console.error('saveMetadata failed', err);
        return false;
    }
}

/**
 * Write the repository tree (id, name, type, parentId, icon). Payloads
 * live in their own per-type directories.
 */
export async function saveRepository(
    path: string,
    items: Array<Record<string, unknown>>,
): Promise<boolean> {
    if (!hasBackend()) return true;
    try {
        await ensureDir(path);
        // Connections are kept in the connection store, not listed here.
        const stripped = items
            .filter(i => i.type !== 'connection')
            .map(i => {
                const { payload, ...rest } = i as Record<string, unknown> & { payload?: unknown };
                void payload;
                return rest;
            });
        await writeJson(joinPath(path, REPOSITORY_FILE), stripped);
        return true;
    } catch (err) {
        console.error('saveRepository failed', err);
        return false;
    }
}

/**
 * The Save button: the active pipeline, the repository and the metadata, now.
 *
 * True only when all three were written. The button used to clear the unsaved
 * marker before writing, skip the web edition altogether, and clear it even when
 * a write failed - so a tab could read as saved with nothing on disk.
 */
export async function saveNow(
    path: string,
    pipelineId: string,
    pipeline: unknown,
    repo: Array<Record<string, unknown>>,
    metadata: { engine?: string; jobs?: unknown; activeJobId?: string },
): Promise<boolean> {
    const wrotePipeline = pipeline === undefined ? true : await savePipelineFile(path, pipelineId, pipeline);
    const wroteRepo = await saveRepository(path, repo);
    const wroteMeta = await saveMetadata(path, metadata);
    return wrotePipeline && wroteRepo && wroteMeta;
}

/**
 * Drop cached preview rows before a pipeline is written to disk.
 *
 * `sampleRows` holds real rows read from a real source during a preview. The
 * engine never reads them to run a pipeline - the bundle exporter already
 * strips them for exactly this reason (see build.rs) - but that only covered
 * the exported bundle, so the workspace file itself kept live source data
 * indefinitely, and the in-app Git panel then offers to commit it.
 *
 * `schema` is deliberately kept: it is column metadata, not row content, and
 * the planner does read it.
 */
export function stripPreviewRows<T>(pipeline: T): T {
    const doc = pipeline as unknown as { nodes?: unknown[] };
    if (!doc || typeof doc !== 'object' || !Array.isArray(doc.nodes)) return pipeline;
    let stripped = false;
    const nodes = doc.nodes.map((entry) => {
        const node = entry as { data?: Record<string, unknown> };
        if (!node || typeof node !== 'object' || !node.data || !('sampleRows' in node.data)) {
            return entry;
        }
        stripped = true;
        const { sampleRows: _previewRows, ...rest } = node.data;
        return { ...(entry as object), data: rest };
    });
    return stripped ? ({ ...(pipeline as object), nodes } as T) : pipeline;
}

export async function savePipelineFile(
    path: string,
    pipelineId: string,
    pipeline: unknown,
): Promise<boolean> {
    if (!hasBackend()) return true;
    try {
        const dir = joinPath(path, PIPELINES_DIR);
        await ensureDir(dir);
        await writeJson(joinPath(dir, `${pipelineId}.json`), stripPreviewRows(pipeline));
        return true;
    } catch (err) {
        console.error('savePipelineFile failed', err);
        return false;
    }
}

export async function saveItemPayload(
    path: string,
    itemType: string,
    itemId: string,
    payload: unknown,
    name?: string,
): Promise<boolean> {
    if (!hasBackend()) return true;
    if (itemType === 'connection') {
        try {
            await saveStoredConnection(path, itemId, name ?? itemId, payload);
            return true;
        } catch (err) {
            // A failed save keeps the item changed, so the editor retries it.
            console.error('saving the connection failed', err);
            return false;
        }
    }
    const dir = PAYLOAD_DIR_BY_TYPE[itemType];
    if (!dir) return true;
    try {
        const folder = joinPath(path, dir);
        await ensureDir(folder);
        // 'pipeline' maps to the same directory savePipelineFile writes, so this
        // is a second door onto the same file and needs the same preview-row
        // stripping, or a pipeline saved through here keeps live source rows.
        const toWrite = itemType === 'pipeline' ? stripPreviewRows(payload) : payload;
        await writeJson(joinPath(folder, `${itemId}.json`), toWrite);
        return true;
    } catch (err) {
        console.error('saveItemPayload failed', err);
        return false;
    }
}

export async function deleteItemPayload(
    path: string,
    itemType: string,
    itemId: string,
): Promise<void> {
    if (!hasBackend()) return;
    if (itemType === 'connection') {
        try {
            await deleteStoredConnection(path, itemId);
        } catch (err) {
            console.warn('deleting the connection failed', err);
        }
        return;
    }
    const dir = PAYLOAD_DIR_BY_TYPE[itemType];
    if (!dir) return;
    try {
        const { exists, remove } = await fs();
        const file = joinPath(path, dir, `${itemId}.json`);
        if (await exists(file)) await remove(file);
    } catch (err) {
        console.warn('deleteItemPayload failed', err);
    }
}

// ---- Recycle bin -------------------------------------------------------

/** Where the recycle bin keeps removed items, inside the workspace. */
const TRASH_DIR = '.duckle/trash';

/** The file an item keeps its content in, relative to the workspace; null for
 * one with none (a folder, the project). */
export function itemFile(type: string, id: string): string | null {
    const dir = PAYLOAD_DIR_BY_TYPE[type];
    return dir ? `${dir}/${id}.json` : null;
}

/**
 * Move items removed from the project tree into the recycle bin. Each one's
 * entry is written before its file is removed, so a write that fails leaves
 * the file where it was instead of losing it.
 */
export async function moveToTrash(
    path: string,
    removed: TrashItem[],
    batch: string,
    deletedAt: string,
): Promise<void> {
    if (!hasBackend() || removed.length === 0) return;
    try {
        const { exists, mkdir, readTextFile, writeTextFile, remove } = await fs();
        const dir = joinPath(path, ...TRASH_DIR.split('/'));
        await mkdir(dir, { recursive: true });
        for (const item of removed) {
            const rel = itemFile(item.type, item.id);
            const file = rel ? joinPath(path, ...rel.split('/')) : null;
            const content = file && (await exists(file)) ? await readTextFile(file) : null;
            const entry = trashEntry(item, batch, deletedAt, content === null ? null : rel, content);
            await writeTextFile(joinPath(dir, trashFileName(batch, item.id)), JSON.stringify(entry, null, 2));
            if (file && content !== null) await remove(file);
        }
    } catch (err) {
        console.warn('moveToTrash failed', err);
    }
}

/** Everything in the recycle bin. A damaged entry is skipped, not fatal. */
export async function listTrash(path: string): Promise<TrashEntry[]> {
    if (!hasBackend()) return [];
    const dir = joinPath(path, ...TRASH_DIR.split('/'));
    const { readTextFile } = await fs();
    const entries: TrashEntry[] = [];
    for (const name of await readDirEntries(dir)) {
        try {
            entries.push(JSON.parse(await readTextFile(joinPath(dir, name))) as TrashEntry);
        } catch (err) {
            console.warn(`recycle bin: skipped ${name}`, err);
        }
    }
    return entries;
}

/**
 * Put `entries` back: their files, then their places in repository.json, then
 * take them out of the bin. A file already back at its path is left alone.
 * The caller reloads the workspace from disk afterwards.
 */
export async function restoreFromTrash(
    path: string,
    entries: TrashEntry[],
    repo: TrashItem[],
): Promise<void> {
    if (!hasBackend()) return;
    const { exists, mkdir, writeTextFile } = await fs();
    for (const entry of entries) {
        if (!entry.file || entry.content === null) continue;
        const parts = entry.file.split('/');
        const target = joinPath(path, ...parts);
        if (await exists(target)) continue;
        await mkdir(joinPath(path, ...parts.slice(0, -1)), { recursive: true });
        await writeTextFile(target, entry.content);
    }
    await saveRepository(path, restoredRepo(repo, entries) as Array<Record<string, unknown>>);
    await purgeFromTrash(path, entries);
}

/** Remove `entries` from the recycle bin for good. */
export async function purgeFromTrash(path: string, entries: TrashEntry[]): Promise<void> {
    if (!hasBackend()) return;
    const { exists, remove } = await fs();
    const dir = joinPath(path, ...TRASH_DIR.split('/'));
    for (const entry of entries) {
        const file = joinPath(dir, trashFileName(entry.batch, entry.item.id));
        if (await exists(file)) await remove(file);
    }
}

/**
 * Convenience: write the full workspace state in v2 layout. Used by
 * migration and as a fallback.
 */
export async function saveAll(path: string, state: WorkspaceState): Promise<void> {
    if (!hasBackend()) return;
    await ensureDir(path);
    await saveMetadata(path, {
        engine: state.engine,
        jobs: state.jobs,
        activeJobId: state.activeJobId,
    });
    if (Array.isArray(state.repo)) {
        await saveRepository(path, state.repo as Array<Record<string, unknown>>);
        for (const item of state.repo as Array<Record<string, unknown>>) {
            const itype = typeof item.type === 'string' ? item.type : '';
            if (itype === 'pipeline' || itype === 'folder' || itype === 'project') continue;
            const payload = (item as { payload?: unknown }).payload;
            if (payload !== undefined) {
                await saveItemPayload(path, itype, item.id as string, payload, item.name as string | undefined);
            }
        }
    }
    if (state.pipelineData) {
        for (const [id, pipeline] of Object.entries(state.pipelineData)) {
            await savePipelineFile(path, id, pipeline);
        }
    }
}

// Kept for backwards compatibility - callers that just want to write
// everything in one shot can still call saveWorkspace().
export const saveWorkspace = saveAll;

// Expose for cleanup utilities.
export async function listPipelineFiles(path: string): Promise<string[]> {
    return readDirEntries(joinPath(path, PIPELINES_DIR));
}
