// The guide documents shipped inside the app: the user guide (`manual.<lang>.md`)
// and the architecture guide (`architecture.<lang>.md`). Markdown and images
// under this folder are bundled at build time, so updating them means
// rebuilding the app. A workspace may carry its own copies in
// `<workspace>/guide/`, which are read first and need no rebuild.
// A UI language with its own `<doc>.<lang>.md` gets that document; any other
// Chinese variant gets Simplified Chinese, and everything else gets English.

import { guideLoad, type GuideDoc } from '../tauri-bridge';

export type { GuideDoc };

const CHINESE_LANG = 'zh-CN';
const DEFAULT_LANG = 'en';

const DOCS = import.meta.glob<string>('./{manual,architecture}.*.md', { query: '?raw', import: 'default' });
const IMAGES = import.meta.glob<string>('./images/**/*.{png,jpg,jpeg,gif,webp,svg}', {
    query: '?url',
    import: 'default',
    eager: true,
});

function docKey(doc: GuideDoc, lang: string): string {
    return `./${doc}.${lang}.md`;
}

export function resolveDocLang(doc: GuideDoc, lang: string | undefined): string {
    const isChinese = lang?.toLowerCase().startsWith('zh') ?? false;
    const candidates = [lang, isChinese ? CHINESE_LANG : undefined, DEFAULT_LANG, CHINESE_LANG].filter(
        (l): l is string => !!l,
    );
    return candidates.find(l => docKey(doc, l) in DOCS) ?? DEFAULT_LANG;
}

export async function loadBundledDoc(doc: GuideDoc, lang: string | undefined): Promise<string> {
    const load = DOCS[docKey(doc, resolveDocLang(doc, lang))];
    if (!load) throw new Error(`No ${doc} guide for ${lang ?? DEFAULT_LANG}`);
    return load();
}

export type LoadedGuide = {
    markdown: string;
    /** Pictures that came with a workspace guide, by their `images/...` path. */
    images: Record<string, string>;
    source: 'workspace' | 'bundled';
};

/** The workspace's own copy of `doc` (`<workspace>/guide/<doc>.<lang>.md`) when
 *  it has one, otherwise the one bundled with the app. */
export async function loadGuide(
    workspacePath: string | null,
    doc: GuideDoc,
    lang: string | undefined,
): Promise<LoadedGuide> {
    if (workspacePath) {
        try {
            const own = await guideLoad(workspacePath, doc, lang);
            if (own) return { markdown: own.markdown, images: own.images ?? {}, source: 'workspace' };
        } catch (e) {
            console.warn('workspace guide unavailable, using the bundled one', e);
        }
    }
    return { markdown: await loadBundledDoc(doc, lang), images: {}, source: 'bundled' };
}

/** Maps a guide's `./images/x.png` (or `images/x.png`) to its URL: a picture
 *  shipped with the workspace guide first, then the bundled one; anything else
 *  (http links, data URLs) passes through unchanged. */
export function resolveGuideImage(src: string | undefined, workspaceImages: Record<string, string> = {}): string | undefined {
    if (!src) return src;
    const rel = src.replace(/^\.\//, '');
    if (!rel.startsWith('images/')) return src;
    let decoded = rel;
    try {
        decoded = decodeURIComponent(rel);
    } catch {
        // keep it as written
    }
    return workspaceImages[decoded] ?? IMAGES[`./${decodeURI(rel)}`] ?? src;
}

/** GitHub-style heading anchor: `## 4. 排错指南` -> `4-排错指南`. */
export function slugifyHeading(text: string): string {
    return text
        .trim()
        .toLowerCase()
        .replace(/[^\p{L}\p{N}\s_-]/gu, '')
        .replace(/\s+/g, '-');
}
