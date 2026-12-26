import { useEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { DiffEditor, Editor } from '@monaco-editor/react';
import { ArrowLeftRight, ChevronDown, ChevronUp, FoldVertical, Space, UnfoldVertical, X } from 'lucide-react';
import { formatAppError } from '../../shared/i18n';
import type { Content, Diff, PreviewTarget, Report as ReportData } from '../../shared/types';
import { i18n } from '../i18n';
import '../monaco';
import type { monaco } from '../monaco';
import { call, useApp } from '../state';
import { resolveAnchoredLineRange, type ResolvedLineRange } from '../workbench';
import { Report } from './Report';
import { ScrollArea } from './ScrollArea';

let collateThemesRegistered = false;
function ensureCollateThemes(ns: typeof monaco) {
  if (collateThemesRegistered) return;
  collateThemesRegistered = true;
  const darkBase = {
    'editor.background': '#1e1e1e',
    'editorGutter.background': '#1e1e1e',
    'editorLineNumber.foreground': '#7c7c82',
    'editorLineNumber.activeForeground': '#dcdcdc',
    'editor.lineHighlightBackground': '#28282b',
    'editor.lineHighlightBorder': '#00000000',
    'editorWidget.background': '#323236',
    'editorWidget.border': '#ffffff2e',
    'input.background': '#1b1b1c',
    'input.border': '#ffffff26',
    'scrollbarSlider.background': '#ffffff1a',
    'scrollbarSlider.hoverBackground': '#ffffff2e',
    'scrollbarSlider.activeBackground': '#ffffff40',
    'diffEditor.border': '#ffffff1a',
    'diffEditor.insertedTextBackground': '#57b87a33',
    'diffEditor.insertedLineBackground': '#57b87a1a',
    'diffEditor.removedTextBackground': '#f4877133',
    'diffEditor.removedLineBackground': '#f487711c',
    'diffEditor.diagonalFill': '#2d2d30',
    'diffEditorGutter.insertedLineBackground': '#57b87a2e',
    'diffEditorGutter.removedLineBackground': '#f487712e',
    'editorOverviewRuler.border': '#00000000',
  };
  const lightBase = {
    'editor.background': '#ffffff',
    'editorGutter.background': '#ffffff',
    'editorLineNumber.foreground': '#94a0b2',
    'editorLineNumber.activeForeground': '#4a5365',
    'editor.lineHighlightBackground': '#f6f8fb',
    'editor.lineHighlightBorder': '#00000000',
    'editorWidget.background': '#ffffff',
    'editorWidget.border': '#0f172a21',
    'input.background': '#ffffff',
    'input.border': '#0f172a1f',
    'scrollbarSlider.background': '#0f172a1c',
    'scrollbarSlider.hoverBackground': '#0f172a33',
    'scrollbarSlider.activeBackground': '#0f172a47',
    'diffEditor.border': '#0f172a16',
    'diffEditor.insertedTextBackground': '#16a34a36',
    'diffEditor.insertedLineBackground': '#16a34a1c',
    'diffEditor.removedTextBackground': '#dc262630',
    'diffEditor.removedLineBackground': '#dc262618',
    'diffEditor.diagonalFill': '#f4f5f7',
    'diffEditorGutter.insertedLineBackground': '#16a34a2e',
    'diffEditorGutter.removedLineBackground': '#dc26262a',
    'editorOverviewRuler.border': '#00000000',
  };
  ns.editor.defineTheme('collate-dark-cyan', {
    base: 'vs-dark',
    inherit: true,
    rules: [],
    colors: {
      ...darkBase,
      'editor.selectionBackground': '#0ea5e938',
      'sash.hoverBorder': '#0ea5e9',
      focusBorder: '#5cd3fa',
      'editorBracketMatch.background': '#0ea5e922',
      'editorBracketMatch.border': '#5cd3fa66',
    },
  });
  ns.editor.defineTheme('collate-dark-cobalt', {
    base: 'vs-dark',
    inherit: true,
    rules: [],
    colors: {
      ...darkBase,
      'editor.selectionBackground': '#3b76f638',
      'sash.hoverBorder': '#3b76f6',
      focusBorder: '#7aa4f8',
      'editorBracketMatch.background': '#3b76f622',
      'editorBracketMatch.border': '#7aa4f866',
    },
  });
  ns.editor.defineTheme('collate-dark-copper', {
    base: 'vs-dark',
    inherit: true,
    rules: [],
    colors: {
      ...darkBase,
      'editor.selectionBackground': '#df6f3238',
      'sash.hoverBorder': '#df6f32',
      focusBorder: '#f0945a',
      'editorBracketMatch.background': '#df6f3222',
      'editorBracketMatch.border': '#f0945a66',
    },
  });
  ns.editor.defineTheme('collate-light-cyan', {
    base: 'vs',
    inherit: true,
    rules: [],
    colors: {
      ...lightBase,
      'editor.selectionBackground': '#0284c726',
      'sash.hoverBorder': '#0284c7',
      focusBorder: '#0284c7',
      'editorBracketMatch.background': '#0284c718',
      'editorBracketMatch.border': '#0284c759',
    },
  });
  ns.editor.defineTheme('collate-light-cobalt', {
    base: 'vs',
    inherit: true,
    rules: [],
    colors: {
      ...lightBase,
      'editor.selectionBackground': '#2563eb26',
      'sash.hoverBorder': '#2563eb',
      focusBorder: '#2563eb',
      'editorBracketMatch.background': '#2563eb18',
      'editorBracketMatch.border': '#2563eb59',
    },
  });
  ns.editor.defineTheme('collate-light-copper', {
    base: 'vs',
    inherit: true,
    rules: [],
    colors: {
      ...lightBase,
      'editor.selectionBackground': '#c2511a26',
      'sash.hoverBorder': '#cc5820',
      focusBorder: '#c2511a',
      'editorBracketMatch.background': '#c2511a18',
      'editorBracketMatch.border': '#c2511a59',
    },
  });
  ns.editor.defineTheme('collate-dark-macaron', {
    base: 'vs-dark',
    inherit: true,
    rules: [],
    colors: {
      ...darkBase,
      'diffEditor.insertedTextBackground': '#84e1be2e',
      'diffEditor.insertedLineBackground': '#84e1be18',
      'diffEditor.removedTextBackground': '#f78ba030',
      'diffEditor.removedLineBackground': '#f78ba01a',
      'diffEditorGutter.insertedLineBackground': '#84e1be2b',
      'diffEditorGutter.removedLineBackground': '#f78ba02b',
      'editor.selectionBackground': '#d9649238',
      'sash.hoverBorder': '#d96492',
      focusBorder: '#f69ec0',
      'editorBracketMatch.background': '#d9649222',
      'editorBracketMatch.border': '#f69ec066',
    },
  });
  ns.editor.defineTheme('collate-light-macaron', {
    base: 'vs',
    inherit: true,
    rules: [],
    colors: {
      ...lightBase,
      'editorLineNumber.foreground': '#aa98b0',
      'editorLineNumber.activeForeground': '#5c4b61',
      'editor.lineHighlightBackground': '#fbf1f5',
      'editorWidget.background': '#ffffff',
      'editorWidget.border': '#5a385826',
      'input.background': '#ffffff',
      'input.border': '#5a385824',
      'scrollbarSlider.background': '#5a385829',
      'scrollbarSlider.hoverBackground': '#5a385847',
      'scrollbarSlider.activeBackground': '#5a38586b',
      'diffEditor.border': '#5a385816',
      'diffEditor.insertedTextBackground': '#26876736',
      'diffEditor.insertedLineBackground': '#84d6b528',
      'diffEditor.removedTextBackground': '#d6455d30',
      'diffEditor.removedLineBackground': '#ffb8c62e',
      'diffEditor.diagonalFill': '#fbf1f5',
      'diffEditorGutter.insertedLineBackground': '#2687672e',
      'diffEditorGutter.removedLineBackground': '#d6455d2a',
      'editor.selectionBackground': '#d45b8826',
      'sash.hoverBorder': '#d45b88',
      focusBorder: '#c44d7a',
      'editorBracketMatch.background': '#d45b8818',
      'editorBracketMatch.border': '#c44d7a59',
    },
  });
  ns.editor.defineTheme('collate-dark-pixel-lemon', {
    base: 'vs-dark',
    inherit: true,
    rules: [],
    colors: {
      ...darkBase,
      'editor.background': '#141417',
      'editorGutter.background': '#141417',
      'editorLineNumber.foreground': '#6f6b61',
      'editorLineNumber.activeForeground': '#f5f2e8',
      'editor.lineHighlightBackground': '#202026',
      'editorWidget.background': '#23232a',
      'editorWidget.border': '#f5f2e859',
      'input.background': '#121215',
      'input.border': '#f5f2e842',
      'scrollbarSlider.background': '#f5f2e824',
      'scrollbarSlider.hoverBackground': '#f5f2e83d',
      'scrollbarSlider.activeBackground': '#f5f2e859',
      'diffEditor.border': '#f5f2e824',
      'diffEditor.insertedTextBackground': '#4ade8030',
      'diffEditor.insertedLineBackground': '#4ade8018',
      'diffEditor.removedTextBackground': '#ff6b7a30',
      'diffEditor.removedLineBackground': '#ff6b7a1a',
      'diffEditor.diagonalFill': '#1c1c21',
      'diffEditorGutter.insertedLineBackground': '#4ade802e',
      'diffEditorGutter.removedLineBackground': '#ff6b7a2e',
      'editor.selectionBackground': '#ffd43b30',
      'sash.hoverBorder': '#ffd43b',
      focusBorder: '#ffd43b',
      'editorBracketMatch.background': '#ffd43b24',
      'editorBracketMatch.border': '#ffd43b80',
    },
  });
  ns.editor.defineTheme('collate-light-pixel-lemon', {
    base: 'vs',
    inherit: true,
    rules: [],
    colors: {
      ...lightBase,
      'editor.background': '#faf7ee',
      'editorGutter.background': '#faf7ee',
      'editorLineNumber.foreground': '#8e8b95',
      'editorLineNumber.activeForeground': '#141416',
      'editor.lineHighlightBackground': '#f3eee0',
      'editorWidget.background': '#ffffff',
      'editorWidget.border': '#14141699',
      'input.background': '#ffffff',
      'input.border': '#14141647',
      'scrollbarSlider.background': '#14141624',
      'scrollbarSlider.hoverBackground': '#14141642',
      'scrollbarSlider.activeBackground': '#14141666',
      'diffEditor.border': '#14141624',
      'diffEditor.insertedTextBackground': '#137a4733',
      'diffEditor.insertedLineBackground': '#34d39924',
      'diffEditor.removedTextBackground': '#cc29362e',
      'diffEditor.removedLineBackground': '#ff6b7a24',
      'diffEditor.diagonalFill': '#f1ecdc',
      'diffEditorGutter.insertedLineBackground': '#137a472e',
      'diffEditorGutter.removedLineBackground': '#cc29362a',
      'editor.selectionBackground': '#ffd43b4d',
      'sash.hoverBorder': '#141416',
      focusBorder: '#8a5600',
      'editorBracketMatch.background': '#ffd43b40',
      'editorBracketMatch.border': '#14141688',
    },
  });
}
/** 预览身份键：用于判断点击是否命中同一跳转目标（含行范围，忽略 UI 位置与重跳计数）。 */
export function previewIdentity(target: PreviewTarget) {
  return JSON.stringify(
    Object.fromEntries(
      Object.entries(target).filter(
        ([key]) => !['title', 'position', 'origin', 'anchors', 'jumpNonce'].includes(key),
      ),
    ),
  );
}
/** 内容加载键：同文件不同行号共享同一内容键，连续跳转时不重复请求 IPC 也不卸载 Monaco。 */
export function previewContentKey(target: PreviewTarget) {
  return JSON.stringify(
    Object.fromEntries(
      Object.entries(target).filter(
        ([key]) => !['title', 'position', 'origin', 'line', 'endLine', 'anchors', 'jumpNonce'].includes(key),
      ),
    ),
  );
}
function language(file: string) {
  const pathPart = file.split(' · ')[0];
  const base = pathPart.split('/').pop()?.toLowerCase() ?? '';
  if (base === 'dockerfile' || base.startsWith('dockerfile.')) return 'dockerfile';
  const ext = base.includes('.') ? base.split('.').pop() : '';
  return (
    (
      {
        ts: 'typescript',
        tsx: 'typescript',
        mts: 'typescript',
        cts: 'typescript',
        js: 'javascript',
        jsx: 'javascript',
        mjs: 'javascript',
        cjs: 'javascript',
        rs: 'rust',
        py: 'python',
        json: 'json',
        jsonc: 'json',
        md: 'markdown',
        mdx: 'markdown',
        css: 'css',
        scss: 'scss',
        less: 'less',
        html: 'html',
        htm: 'html',
        xml: 'xml',
        svg: 'xml',
        sql: 'sql',
        yml: 'yaml',
        yaml: 'yaml',
        toml: 'ini',
        ini: 'ini',
        cfg: 'ini',
        go: 'go',
        java: 'java',
        c: 'cpp',
        h: 'cpp',
        cc: 'cpp',
        cpp: 'cpp',
        cxx: 'cpp',
        hpp: 'cpp',
        cs: 'csharp',
        php: 'php',
        rb: 'ruby',
        kt: 'kotlin',
        kts: 'kotlin',
        swift: 'swift',
        sh: 'shell',
        bash: 'shell',
        zsh: 'shell',
        ps1: 'powershell',
        bat: 'bat',
        cmd: 'bat',
        graphql: 'graphql',
        gql: 'graphql',
        proto: 'protobuf',
      } as Record<string, string>
    )[ext ?? ''] ?? 'plaintext'
  );
}
function Special({ content, side }: { content: Content; side: string }) {
  const { t } = useTranslation('workbench');
  return (
    <div className="content-special">
      <strong>{side}</strong>
      <p>
        {content.kind === 'absent'
          ? t('preview.absent')
          : content.kind === 'gitlink'
            ? t('preview.gitlink', { oid: content.gitOid ?? '' })
            : content.binary
              ? t('preview.binaryBytes', { bytes: content.byteLength.toLocaleString() })
              : content.truncated && content.text == null
                ? t('preview.tooLargeBytes', { bytes: content.byteLength.toLocaleString() })
                : t('preview.fileBytesMode', {
                    bytes: content.byteLength.toLocaleString(),
                    mode: content.mode,
                  })}
      </p>
    </div>
  );
}
export function Preview({
  target,
  close,
  open,
}: {
  target: PreviewTarget;
  close: () => void;
  open?: (target: PreviewTarget) => void;
}) {
  const { t } = useTranslation(['workbench', 'common']);
  const [loaded, setLoaded] = useState<{
      key: string;
      title: string;
      data: Diff | Content | ReportData;
    } | null>(null),
    [loading, setLoading] = useState(false),
    [error, setError] = useState(''),
    [inline, setInline] = useState(false),
    [collapseUnchanged, setCollapseUnchanged] = useState(true),
    [showWhitespace, setShowWhitespace] = useState(false),
    [changeTotal, setChangeTotal] = useState<number | null>(null),
    [changeIndex, setChangeIndex] = useState(-1),
    [editorMounted, setEditorMounted] = useState(0),
    [diffMounted, setDiffMounted] = useState(0);
  const diffRef = useRef<monaco.editor.IStandaloneDiffEditor | null>(null);
  const editorRef = useRef<monaco.editor.IStandaloneCodeEditor | null>(null);
  const monacoRef = useRef<typeof monaco | null>(null);
  const jumpDecorationsRef = useRef<monaco.editor.IEditorDecorationsCollection | null>(null);
  const changeIndexRef = useRef(-1);
  const targetRef = useRef(target);
  targetRef.current = target;
  const contentKey = previewContentKey(target);
  const theme = useApp((s) => s.theme);
  const accent = useApp((s) => s.accent);
  const editorTheme = `collate-${theme}-${accent}`;
  const fingerprint = useApp((s) =>
    target.kind === 'change' ? s.statuses[target.repoId]?.expected.fingerprint : undefined,
  );
  const prevContentKeyRef = useRef<string | null>(null);
  const ref = useRef<HTMLDivElement>(null);
  const data = loaded?.data ?? null;
  const isDataCurrent = loaded?.key === contentKey;
  const activeLanguageTitle = loaded?.title ?? target.title;
  useEffect(() => {
    const current = targetRef.current;
    const isTargetChanged = prevContentKeyRef.current !== contentKey;
    prevContentKeyRef.current = contentKey;
    let active = true;
    // 切换目标文件时保留已有编辑器内容直到新内容就绪，避免卸载重装 Monaco 造成抽屉闪白抖动；
    // 同一文件因仓库 fingerprint 变动触发静默刷新，保留滚动与选区。
    if (isTargetChanged) {
      setError('');
      setLoading(true);
      changeIndexRef.current = -1;
      setChangeIndex(-1);
      setChangeTotal(null);
      jumpDecorationsRef.current?.clear();
      jumpDecorationsRef.current = null;
    }
    const load =
      current.kind === 'change'
        ? call(
            window.collate.git.diff({
              repoId: current.repoId,
              pathKey: current.pathKey,
              oldPathKey: current.oldPathKey,
              group: current.group,
            }),
          )
        : current.kind === 'working'
          ? call(window.collate.files.read({ workspaceId: current.workspaceId, pathKey: current.pathKey }))
          : current.kind === 'commit'
            ? call(
                window.collate.git.commitDiff({
                  repoId: current.repoId,
                  commitOid: current.commitOid,
                  pathKey: current.pathKey,
                }),
              )
            : current.kind === 'snapshot'
              ? call(
                  window.collate.snapshot.diff({ snapshotId: current.snapshotId, pathKey: current.pathKey }),
                )
              : current.kind === 'reportFile'
                ? call(
                    window.collate.reports.readFile({
                      reportId: current.reportId,
                      repoId: current.repoId,
                      path: current.path,
                    }),
                  )
                : call(window.collate.reports.get({ reportId: current.reportId }));
    void load
      .then((result) => {
        if (!active) return;
        setError('');
        setLoading(false);
        setLoaded((prev) => {
          if (
            !isTargetChanged &&
            prev &&
            prev.key === contentKey &&
            'before' in prev.data &&
            'before' in result &&
            prev.data.path === result.path &&
            prev.data.oldPath === result.oldPath &&
            prev.data.before.kind === result.before.kind &&
            prev.data.after.kind === result.after.kind &&
            prev.data.before.text === result.before.text &&
            prev.data.after.text === result.after.text &&
            prev.data.before.binary === result.before.binary &&
            prev.data.after.binary === result.after.binary &&
            prev.data.before.truncated === result.before.truncated &&
            prev.data.after.truncated === result.after.truncated
          ) {
            return prev;
          }
          return { key: contentKey, title: current.title, data: result };
        });
        if (
          isTargetChanged &&
          !(current.kind === 'reportFile' || current.kind === 'snapshot' ? current.line : undefined)
        ) {
          window.requestAnimationFrame(() => {
            if (!active) return;
            diffRef.current?.getOriginalEditor().setScrollTop(0);
            diffRef.current?.getModifiedEditor().setScrollTop(0);
            editorRef.current?.setScrollTop(0);
          });
        }
      })
      .catch((e) => {
        if (active) {
          setLoading(false);
          setError(formatAppError(e, i18n.t));
        }
      });
    return () => {
      active = false;
    };
  }, [contentKey, fingerprint]);
  function syncChangeCount() {
    const changes = diffRef.current?.getLineChanges();
    const total = changes ? changes.length : null;
    let index = changeIndexRef.current;
    if (total === null || total === 0) index = -1;
    else if (index >= total) index = total - 1;
    changeIndexRef.current = index;
    setChangeTotal(total);
    setChangeIndex(index);
  }
  function goChange(direction: 1 | -1) {
    const editor = diffRef.current;
    const ns = monacoRef.current;
    const changes = editor?.getLineChanges();
    if (!editor || !ns || !changes?.length) return;
    const total = changes.length;
    const next =
      changeIndexRef.current < 0
        ? direction === 1
          ? 0
          : total - 1
        : (((changeIndexRef.current + direction) % total) + total) % total;
    const change = changes[next];
    changeIndexRef.current = next;
    setChangeIndex(next);
    // 选区进入被折叠的未变更区域时，Monaco 监听光标变化会自动展开该区域
    const targets: Array<[monaco.editor.IStandaloneCodeEditor, number, number]> = [
      [
        editor.getModifiedEditor(),
        Math.max(1, change.modifiedStartLineNumber),
        Math.max(change.modifiedStartLineNumber, change.modifiedEndLineNumber),
      ],
    ];
    if (
      change.originalStartLineNumber >= 1 &&
      change.originalEndLineNumber >= change.originalStartLineNumber
    ) {
      targets.push([
        editor.getOriginalEditor(),
        Math.max(1, change.originalStartLineNumber),
        Math.max(change.originalStartLineNumber, change.originalEndLineNumber),
      ]);
    }
    for (const [sub, start, end] of targets) {
      const model = sub.getModel();
      if (!model || start > model.getLineCount()) continue;
      const clampedEnd = Math.min(end, model.getLineCount());
      sub.setSelection(new ns.Range(start, 1, clampedEnd, model.getLineMaxColumn(clampedEnd)));
      sub.revealRangeInCenter(new ns.Range(start, 1, clampedEnd, 1));
    }
    window.requestAnimationFrame(() => {
      for (const [sub, start, end] of targets) {
        const model = sub.getModel();
        if (!model || start > model.getLineCount()) continue;
        const clampedEnd = Math.min(end, model.getLineCount());
        sub.revealRangeInCenter(new ns.Range(start, 1, clampedEnd, 1));
      }
    });
  }
  // Only explicit, whitelisted fields cross IPC. Preview identity is never a filesystem path.
  const isTooLargeDiff = !!(
    data &&
    'before' in data &&
    ((data.before.truncated && data.before.text == null) || (data.after.truncated && data.after.text == null))
  );
  const isTextDiff = !!(
    data &&
    'before' in data &&
    !data.before.binary &&
    !data.after.binary &&
    data.before.kind !== 'gitlink' &&
    data.after.kind !== 'gitlink' &&
    !isTooLargeDiff
  );
  const jumpLine = target.kind === 'reportFile' || target.kind === 'snapshot' ? target.line : undefined;
  const jumpEndLine = target.kind === 'reportFile' || target.kind === 'snapshot' ? target.endLine : undefined;
  const jumpAnchors = target.kind === 'reportFile' ? target.anchors : undefined;
  const jumpNonce = target.kind === 'reportFile' || target.kind === 'snapshot' ? target.jumpNonce : undefined;

  const resolvedJump = useMemo<ResolvedLineRange | null>(() => {
    if (!isDataCurrent || !jumpLine || !data || 'rawMarkdown' in data) return null;
    if (target.kind === 'reportFile' && !('before' in data) && !data.binary && data.kind !== 'absent') {
      return resolveAnchoredLineRange(data.text ?? '', jumpLine, jumpEndLine, jumpAnchors);
    }
    if (target.kind === 'snapshot' && isTextDiff && 'before' in data) {
      return resolveAnchoredLineRange(data.after.text ?? '', jumpLine, jumpEndLine);
    }
    return null;
  }, [isDataCurrent, data, isTextDiff, target.kind, jumpLine, jumpEndLine, jumpAnchors]);

  // 统一处理单文件编辑器与 Diff 编辑器的首次跳转、同文件二次跳转和行范围装饰高亮。
  useEffect(() => {
    const ns = monacoRef.current;
    const sub =
      target.kind === 'reportFile'
        ? editorRef.current
        : target.kind === 'snapshot'
          ? (diffRef.current?.getModifiedEditor() ?? null)
          : null;
    if (!sub || !ns) return;
    jumpDecorationsRef.current?.clear();
    jumpDecorationsRef.current = null;
    if (!resolvedJump) return;
    const model = sub.getModel();
    if (!model) return;
    const lineCount = Math.max(1, model.getLineCount());
    const start = Math.max(1, Math.min(resolvedJump.startLine, lineCount));
    const end = Math.max(start, Math.min(resolvedJump.endLine, lineCount));
    const range = new ns.Range(start, 1, end, 1);
    sub.setSelection(new ns.Range(start, 1, end, model.getLineMaxColumn(end)));
    sub.revealRangeInCenter(range);
    jumpDecorationsRef.current = sub.createDecorationsCollection([
      {
        range,
        options: {
          isWholeLine: true,
          className: 'preview-jump-line',
          linesDecorationsClassName: 'preview-jump-gutter',
        },
      },
    ]);
    const rafId = window.requestAnimationFrame(() => {
      const currentModel = sub.getModel();
      if (!currentModel) return;
      sub.revealRangeInCenter(range);
    });
    return () => window.cancelAnimationFrame(rafId);
  }, [resolvedJump, jumpNonce, target.kind, editorMounted, diffMounted]);

  return (
    <section
      ref={ref}
      className={`preview ${target.position}`}
      aria-label={t('workbench:preview.ariaLabel')}
      onClick={(e) => e.stopPropagation()}
    >
      <header className="preview-header">
        <span className="pill accent">
          {target.kind === 'commit'
            ? target.commitOid.slice(0, 8)
            : target.kind === 'snapshot'
              ? t('workbench:preview.pillSnapshot')
              : target.kind === 'reportFile'
                ? t('workbench:preview.pillSource')
                : target.kind === 'change'
                  ? target.group === 'index'
                    ? t('workbench:preview.pillStaged')
                    : t('workbench:preview.pillWorktree')
                  : t('workbench:preview.pillReadonly')}
        </span>
        <strong title={target.title}>{target.title}</strong>
        {loading && data && <span className="mini-spinner" aria-hidden="true" />}
        {resolvedJump && (
          <span className="pill mono">
            {resolvedJump.endLine > resolvedJump.startLine
              ? `L${resolvedJump.startLine}–L${resolvedJump.endLine}`
              : `L${resolvedJump.startLine}`}
          </span>
        )}
        <span className="spacer" />
        {isTextDiff && (
          <div className="diff-tools">
            <span className="pill diff-count" aria-live="polite">
              {changeTotal === null
                ? '…'
                : changeTotal === 0
                  ? t('workbench:preview.noChanges')
                  : changeIndex < 0
                    ? t('common:counts.changes', { count: changeTotal })
                    : `${changeIndex + 1} / ${changeTotal}`}
            </span>
            <button
              type="button"
              aria-label={t('workbench:preview.prevChange')}
              title={t('workbench:preview.prevChangeTitle')}
              disabled={!changeTotal}
              onClick={() => goChange(-1)}
            >
              <ChevronUp size={15} />
            </button>
            <button
              type="button"
              aria-label={t('workbench:preview.nextChange')}
              title={t('workbench:preview.nextChangeTitle')}
              disabled={!changeTotal}
              onClick={() => goChange(1)}
            >
              <ChevronDown size={15} />
            </button>
            <span className="title-divider" />
            <button
              type="button"
              className={collapseUnchanged ? 'toggled' : ''}
              aria-pressed={collapseUnchanged}
              aria-label={
                collapseUnchanged
                  ? t('workbench:preview.expandUnchanged')
                  : t('workbench:preview.collapseUnchanged')
              }
              title={
                collapseUnchanged
                  ? t('workbench:preview.expandUnchanged')
                  : t('workbench:preview.collapseUnchanged')
              }
              onClick={() => setCollapseUnchanged(!collapseUnchanged)}
            >
              {collapseUnchanged ? <UnfoldVertical size={15} /> : <FoldVertical size={15} />}
            </button>
            <button
              type="button"
              className={showWhitespace ? 'toggled' : ''}
              aria-pressed={showWhitespace}
              aria-label={
                showWhitespace
                  ? t('workbench:preview.ignoreWhitespace')
                  : t('workbench:preview.showWhitespace')
              }
              title={
                showWhitespace
                  ? t('workbench:preview.ignoreWhitespace')
                  : t('workbench:preview.showWhitespace')
              }
              onClick={() => setShowWhitespace(!showWhitespace)}
            >
              <Space size={15} />
            </button>
            <button
              type="button"
              className={inline ? 'toggled' : ''}
              aria-pressed={inline}
              aria-label={inline ? t('workbench:preview.sideBySideDiff') : t('workbench:preview.inlineDiff')}
              title={inline ? t('workbench:preview.sideBySideDiff') : t('workbench:preview.inlineDiff')}
              onClick={() => setInline(!inline)}
            >
              <ArrowLeftRight size={15} />
            </button>
          </div>
        )}
        <button
          type="button"
          aria-label={t('workbench:preview.closePreview')}
          title={t('workbench:preview.closePreviewTitle')}
          onClick={close}
        >
          <X size={16} />
        </button>
      </header>
      {error ? (
        <div className="empty error-text">{error}</div>
      ) : !data ? (
        <div className="empty">
          <span className="spinner" />
          {t('workbench:preview.loadingFixed')}
        </div>
      ) : 'rawMarkdown' in data ? (
        <ScrollArea layout="fill" axis="both" viewportClassName="preview-scroll">
          <Report report={data} open={open} />
        </ScrollArea>
      ) : 'before' in data ? (
        <>
          <div className="version-labels">
            <span>{t('workbench:preview.beforeLabel', { mode: data.before.mode })}</span>
            <span>{t('workbench:preview.afterLabel', { mode: data.after.mode })}</span>
          </div>
          {data.before.binary ||
          data.after.binary ||
          data.before.kind === 'gitlink' ||
          data.after.kind === 'gitlink' ||
          isTooLargeDiff ? (
            <div className="binary-diff">
              <Special side="Before" content={data.before} />
              <Special side="After" content={data.after} />
            </div>
          ) : (
            <DiffEditor
              keepCurrentOriginalModel
              keepCurrentModifiedModel
              beforeMount={ensureCollateThemes}
              onMount={(editor, ns) => {
                diffRef.current = editor;
                monacoRef.current = ns;
                setDiffMounted((n) => n + 1);
                const models = editor.getModel();
                editor.onDidUpdateDiff(syncChangeCount);
                syncChangeCount();
                for (const sub of [editor.getOriginalEditor(), editor.getModifiedEditor()]) {
                  sub.addCommand(ns.KeyMod.Alt | ns.KeyCode.ArrowDown, () => goChange(1));
                  sub.addCommand(ns.KeyMod.Alt | ns.KeyCode.ArrowUp, () => goChange(-1));
                }
                editor.onDidDispose(() =>
                  queueMicrotask(() => {
                    if (diffRef.current === editor) {
                      jumpDecorationsRef.current?.clear();
                      jumpDecorationsRef.current = null;
                      diffRef.current = null;
                    }
                    models?.original.dispose();
                    models?.modified.dispose();
                  }),
                );
              }}
              theme={editorTheme}
              language={language(activeLanguageTitle)}
              original={data.before.text ?? ''}
              modified={data.after.text ?? ''}
              options={{
                readOnly: true,
                originalEditable: false,
                renderSideBySide: !inline,
                useInlineViewWhenSpaceIsLimited: false,
                ignoreTrimWhitespace: !showWhitespace,
                hideUnchangedRegions: { enabled: collapseUnchanged },
                maxComputationTime: 5000,
                minimap: { enabled: false },
                fontSize: 12.5,
                lineHeight: 20,
                automaticLayout: true,
                scrollBeyondLastLine: false,
                wordWrap: 'off',
                domReadOnly: true,
                links: false,
                renderOverviewRuler: false,
              }}
            />
          )}
          {isTooLargeDiff && <div className="notice">{t('workbench:preview.diffTooLargeNotice')}</div>}
        </>
      ) : data.binary || data.kind === 'absent' ? (
        <Special side={t('workbench:preview.fileSide')} content={data} />
      ) : (
        <>
          {resolvedJump?.relocated && resolvedJump.originalLine !== undefined && (
            <div className="notice preview-relocated-notice">
              {t('workbench:preview.relocatedNotice', {
                from: resolvedJump.originalLine,
                to: resolvedJump.startLine,
              })}
            </div>
          )}
          <Editor
            keepCurrentModel
            beforeMount={ensureCollateThemes}
            onMount={(editor, ns) => {
              editorRef.current = editor;
              monacoRef.current = ns;
              setEditorMounted((n) => n + 1);
              const model = editor.getModel();
              editor.onDidDispose(() =>
                queueMicrotask(() => {
                  if (editorRef.current === editor) {
                    jumpDecorationsRef.current?.clear();
                    jumpDecorationsRef.current = null;
                    editorRef.current = null;
                  }
                  model?.dispose();
                }),
              );
            }}
            theme={editorTheme}
            language={language(activeLanguageTitle)}
            value={data.text ?? ''}
            options={{
              readOnly: true,
              domReadOnly: true,
              minimap: { enabled: false },
              fontSize: 12.5,
              lineHeight: 20,
              automaticLayout: true,
              scrollBeyondLastLine: false,
              links: false,
            }}
          />
        </>
      )}
    </section>
  );
}
