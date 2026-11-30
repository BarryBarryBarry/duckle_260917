import { useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import {
    Activity,
    CircleCheck,
    Clipboard,
    Download,
    FileCode,
    FileText,
    MoreHorizontal,
    Play,
    Plus,
    Save,
    Server,
    Square,
    Upload,
    Workflow,
    X,
    Zap,
    Home,
    ArrowLeftToLine,
    ArrowRightToLine,
} from 'lucide-react';
import { useContextMenu, type MenuItem } from './ContextMenu';
import { MORE_MENU_DEPLOY, MORE_MENU_IMPORT_TALEND, TOOLBAR_HOME, TOOLBAR_LIVE_PREVIEW } from '../features';

export type Job = {
    id: string;
    name: string;
    dirty: boolean;
};

type Props = {
    jobs: Job[];
    activeJobId: string;
    isRunning: boolean;
    onSelectJob: (id: string) => void;
    onCloseJob: (id: string) => void;
    /** Close several tabs at once; `keepId` is the tab the context menu was opened on. */
    onCloseJobs: (ids: string[], keepId: string) => void;
    onNewJob: () => void;
    onRun: () => void;
    onStop: () => void;
    liveMode: boolean;
    onToggleLive: () => void;
    onSave: () => void;
    onValidate: () => void;
    onCopySql: () => void;
    onExportJson: () => void;
    /** Undefined in the web editor: deploying goes through a desktop-only command. */
    onDeploy?: () => void;
    onExportSqlFile: () => void;
    onGenerateDocs: () => void;
    onImportJson: () => void;
    /** Undefined in the web editor, where the engine-side translator is unreachable. */
    onImportJob?: () => void;
    /** Reopen the Home launcher. */
    onGoHome: () => void;
    /** Runs across the workspace, by time, pipeline and status. */
    onOpenRunMetrics?: () => void;
};

export default function EditorHeader({
    jobs,
    activeJobId,
    isRunning,
    onSelectJob,
    onCloseJob,
    onCloseJobs,
    onNewJob,
    onRun,
    onStop,
    liveMode,
    onToggleLive,
    onSave,
    onValidate,
    onCopySql,
    onExportJson,
    onDeploy,
    onExportSqlFile,
    onGenerateDocs,
    onImportJson,
    onImportJob,
    onGoHome,
    onOpenRunMetrics,
}: Props) {
    const { t } = useTranslation();
    const [moreOpen, setMoreOpen] = useState(false);
    const moreRef = useRef<HTMLDivElement>(null);

    useEffect(() => {
        if (!moreOpen) return;
        const onClick = (e: MouseEvent) => {
            if (moreRef.current && !moreRef.current.contains(e.target as Node)) {
                setMoreOpen(false);
            }
        };
        const onKey = (e: KeyboardEvent) => {
            if (e.key === 'Escape') setMoreOpen(false);
        };
        document.addEventListener('mousedown', onClick);
        document.addEventListener('keydown', onKey);
        return () => {
            document.removeEventListener('mousedown', onClick);
            document.removeEventListener('keydown', onKey);
        };
    }, [moreOpen]);

    const fire = (fn: () => void) => () => {
        setMoreOpen(false);
        fn();
    };

    const tabMenu = useContextMenu();

    const onTabContextMenu = (e: React.MouseEvent, index: number) => {
        const job = jobs[index];
        const others = jobs.filter(j => j.id !== job.id).map(j => j.id);
        const left = jobs.slice(0, index).map(j => j.id);
        const right = jobs.slice(index + 1).map(j => j.id);
        const items: MenuItem[] = [
            {
                kind: 'item',
                key: 'close',
                label: t('header.closeThisTab', 'Close'),
                icon: <X size={13} />,
                onClick: () => onCloseJob(job.id),
            },
            {
                kind: 'item',
                key: 'close-others',
                label: t('header.closeOtherTabs', 'Close Others'),
                onClick: () => onCloseJobs(others, job.id),
                disabled: others.length === 0,
            },
            { kind: 'separator', key: 'sep' },
            {
                kind: 'item',
                key: 'close-left',
                label: t('header.closeTabsToLeft', 'Close Tabs to the Left'),
                icon: <ArrowLeftToLine size={13} />,
                onClick: () => onCloseJobs(left, job.id),
                disabled: left.length === 0,
            },
            {
                kind: 'item',
                key: 'close-right',
                label: t('header.closeTabsToRight', 'Close Tabs to the Right'),
                icon: <ArrowRightToLine size={13} />,
                onClick: () => onCloseJobs(right, job.id),
                disabled: right.length === 0,
            },
        ];
        tabMenu.open(e, items);
    };

    return (
        <div className="editor-header">
            <div className="job-tabs" role="tablist" aria-label="Open pipelines">
                {jobs.map((job, index) => {
                    const isActive = job.id === activeJobId;
                    return (
                        <div
                            key={job.id}
                            className={'job-tab' + (isActive ? ' is-active' : '')}
                            role="tab"
                            aria-selected={isActive}
                            onContextMenu={e => onTabContextMenu(e, index)}
                        >
                            <button
                                type="button"
                                className="job-tab-button"
                                onClick={() => onSelectJob(job.id)}
                            >
                                <Workflow size={12} className="job-tab-icon" aria-hidden="true" />
                                <span className="job-tab-name">{job.name}</span>
                                {job.dirty ? (
                                    <span
                                        className="job-tab-dirty"
                                        aria-label={t('header.unsavedChanges')}
                                    />
                                ) : null}
                            </button>
                            <button
                                type="button"
                                className="job-tab-close"
                                onClick={() => onCloseJob(job.id)}
                                aria-label={t('header.closeTab', { name: job.name })}
                            >
                                <X size={12} />
                            </button>
                        </div>
                    );
                })}
                <button
                    type="button"
                    className="job-tab-new"
                    onClick={onNewJob}
                    title={t('header.newPipeline')}
                    aria-label={t('header.newPipeline')}
                >
                    <Plus size={14} />
                </button>
            </div>

            <div className="toolbar">
                {TOOLBAR_HOME ? (
                    <>
                        <button
                            type="button"
                            className="toolbar-icon-button"
                            data-tour="home"
                            onClick={onGoHome}
                            title={t('launcher.goHome', 'Home')}
                            aria-label={t('launcher.goHome', 'Home')}
                        >
                            <Home size={14} />
                        </button>
                        <div className="toolbar-sep" />
                    </>
                ) : null}
                {isRunning ? (
                    <button
                        type="button"
                        className="toolbar-button toolbar-stop"
                        onClick={onStop}
                        title={t('header.stopTooltip')}
                    >
                        <Square size={11} fill="currentColor" />
                        <span>{t('header.stop')}</span>
                    </button>
                ) : (
                    <button
                        type="button"
                        className="toolbar-button toolbar-run"
                        data-tour="run"
                        onClick={onRun}
                        title={t('header.runTooltip')}
                    >
                        <Play size={11} fill="currentColor" />
                        <span>{t('header.run')}</span>
                    </button>
                )}

                {TOOLBAR_LIVE_PREVIEW ? (
                    <button
                        type="button"
                        data-tour="live"
                        className={'toolbar-icon-button' + (liveMode ? ' is-active' : '')}
                        onClick={onToggleLive}
                        title={liveMode ? t('header.liveOnTooltip') : t('header.liveTooltip')}
                        aria-label={t('header.live')}
                        aria-pressed={liveMode}
                    >
                        <Zap size={14} />
                    </button>
                ) : null}

                <div className="toolbar-sep" />

                <button
                    type="button"
                    className="toolbar-icon-button"
                    data-tour="save"
                    onClick={onSave}
                    title={t('header.saveTooltip')}
                    aria-label={t('header.save')}
                >
                    <Save size={14} />
                </button>

                <button
                    type="button"
                    className="toolbar-icon-button"
                    onClick={onValidate}
                    title={t('header.validateTooltip')}
                    aria-label={t('header.validate')}
                >
                    <CircleCheck size={14} />
                </button>

                <div className="toolbar-more" ref={moreRef}>
                    <button
                        type="button"
                        className={
                            'toolbar-icon-button' + (moreOpen ? ' is-active' : '')
                        }
                        onClick={() => setMoreOpen(o => !o)}
                        title={t('header.moreTooltip')}
                        aria-label={t('header.more')}
                        aria-expanded={moreOpen}
                    >
                        <MoreHorizontal size={14} />
                    </button>
                    {moreOpen ? (
                        <div className="toolbar-more-menu" role="menu">
                            {onOpenRunMetrics ? (
                                <button
                                    type="button"
                                    role="menuitem"
                                    className="toolbar-more-item"
                                    onClick={fire(onOpenRunMetrics)}
                                >
                                    <Activity size={13} />
                                    <div>
                                        <div>{t('metrics.title')}</div>
                                        <div className="toolbar-more-desc">
                                            {t('header.runMetricsDesc')}
                                        </div>
                                    </div>
                                </button>
                            ) : null}
                            <button
                                type="button"
                                role="menuitem"
                                className="toolbar-more-item"
                                onClick={fire(onCopySql)}
                            >
                                <Clipboard size={13} />
                                <div>
                                    <div>{t('header.copySql')}</div>
                                    <div className="toolbar-more-desc">
                                        {t('header.copySqlDesc')}
                                    </div>
                                </div>
                            </button>
                            <button
                                type="button"
                                role="menuitem"
                                className="toolbar-more-item"
                                onClick={fire(onExportSqlFile)}
                            >
                                <FileCode size={13} />
                                <div>
                                    <div>{t('header.exportSql')}</div>
                                    <div className="toolbar-more-desc">
                                        {t('header.exportSqlDesc')}
                                    </div>
                                </div>
                            </button>
                            <button
                                type="button"
                                role="menuitem"
                                className="toolbar-more-item"
                                onClick={fire(onGenerateDocs)}
                            >
                                <FileText size={13} />
                                <div>
                                    <div>{t('header.generateDocs')}</div>
                                    <div className="toolbar-more-desc">
                                        {t('header.generateDocsDesc')}
                                    </div>
                                </div>
                            </button>
                            {MORE_MENU_DEPLOY && onDeploy ? (
                                <button
                                    type="button"
                                    role="menuitem"
                                    className="toolbar-more-item"
                                    onClick={fire(onDeploy)}
                                >
                                    <Server size={13} />
                                    <div>
                                        <div>{t('header.deploy', 'Deploy to a server…')}</div>
                                        <div className="toolbar-more-desc">
                                            {t(
                                                'header.deployDesc',
                                                'Send this pipeline to a server you own',
                                            )}
                                        </div>
                                    </div>
                                </button>
                            ) : null}
                            <button
                                type="button"
                                role="menuitem"
                                className="toolbar-more-item"
                                onClick={fire(onExportJson)}
                            >
                                <Download size={13} />
                                <div>
                                    <div>{t('header.exportJson')}</div>
                                    <div className="toolbar-more-desc">
                                        {t('header.exportJsonDesc')}
                                    </div>
                                </div>
                            </button>
                            <button
                                type="button"
                                role="menuitem"
                                className="toolbar-more-item"
                                onClick={fire(onImportJson)}
                            >
                                <Upload size={13} />
                                <div>
                                    <div>{t('header.importJson')}</div>
                                    <div className="toolbar-more-desc">
                                        {t('header.importJsonDesc')}
                                    </div>
                                </div>
                            </button>
                            {MORE_MENU_IMPORT_TALEND && onImportJob ? (
                                <button
                                    type="button"
                                    role="menuitem"
                                    className="toolbar-more-item"
                                    onClick={fire(onImportJob)}
                                >
                                    <Upload size={13} />
                                    <div>
                                        <div>{t('header.importJob', 'Import Talend job...')}</div>
                                        <div className="toolbar-more-desc">
                                            {t(
                                                'header.importJobDesc',
                                                'Translate a Talend .item job into a pipeline',
                                            )}
                                        </div>
                                    </div>
                                </button>
                            ) : null}
                        </div>
                    ) : null}
                </div>
            </div>
            {tabMenu.element}
        </div>
    );
}
