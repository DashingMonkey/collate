import { useRef } from 'react';
import { useTranslation } from 'react-i18next';
import { AlertTriangle, Copy, RotateCcw, Upload, X } from 'lucide-react';
import { useModalDialog } from '../dialog';
import { pushFailDetailText, type PushFailContext, type ResetTarget } from '../workbench';
import { ScrollArea } from './ScrollArea';

/** Reset（Soft / Hard）危险操作确认弹窗（参考 dsh-git-panel ConfirmModal）。 */
export function ResetConfirmModal({
  target,
  busy,
  onCancel,
  onConfirm,
  onRefresh,
}: {
  target: ResetTarget;
  busy: boolean;
  onCancel: () => void;
  onConfirm: () => void;
  onRefresh?: () => void;
}) {
  const { t } = useTranslation(['workbench', 'common']);
  const ref = useRef<HTMLDialogElement>(null);
  const { requestClose } = useModalDialog(ref, {
    initialFocusSelector: '[data-modal-safe-action]',
    contentSelector: '.git-modal-body, .git-modal-foot',
  });
  const handleClose = () => requestClose(onCancel, () => !busy);
  const isHard = target.mode === 'hard';
  const hasConflicts = isHard && target.untrackedConflicts.length > 0;
  return (
    <dialog
      ref={ref}
      tabIndex={-1}
      className="modal modal-sm git-modal"
      aria-labelledby="reset-modal-title"
      onCancel={(event) => {
        event.preventDefault();
        handleClose();
      }}
      onClick={(event) => {
        if (event.target === event.currentTarget) handleClose();
      }}
    >
      <header className="git-modal-head">
        <h2 id="reset-modal-title">
          <AlertTriangle size={15} className="git-modal-warn-icon" />
          <span>
            {t(isHard ? 'workbench:gitModals.hardResetTitle' : 'workbench:gitModals.softResetTitle')}
          </span>
        </h2>
        <button
          className="icon-btn sm"
          aria-label={t('common:actions.close')}
          disabled={busy}
          onClick={handleClose}
        >
          <X size={15} />
        </button>
      </header>
      <div className="git-modal-body">
        <div className="git-modal-meta">
          <span className="pill">{target.repoName}</span>
          <span className="pill">{target.branchName}</span>
          <span className="pill mono">{target.headOid.slice(0, 8)}</span>
        </div>
        <p className="git-modal-note danger">
          {t(isHard ? 'workbench:gitModals.hardResetNote' : 'workbench:gitModals.softResetNote')}
        </p>
        {hasConflicts && (
          <>
            <p className="git-modal-note danger">
              {t('workbench:gitModals.hardResetConflictNote', {
                count: target.untrackedConflicts.length,
              })}
            </p>
            <ScrollArea axis="both" viewportAs="ul" viewportClassName="git-modal-path-list">
              {target.untrackedConflicts.slice(0, 8).map((path) => (
                <li key={path} title={path}>
                  {path}
                </li>
              ))}
            </ScrollArea>
            {target.untrackedConflicts.length > 8 && (
              <p className="git-modal-note warn">
                {t('workbench:gitModals.hardResetDirtyMore', {
                  count: target.untrackedConflicts.length - 8,
                })}
              </p>
            )}
            <p className="git-modal-note warn">{t('workbench:gitModals.hardResetConflictHint')}</p>
          </>
        )}
        {isHard && target.discardPaths.length > 0 && (
          <>
            <p className="git-modal-note danger">
              {t('workbench:gitModals.hardResetDirtyNote', {
                count: target.discardPaths.length,
              })}
            </p>
            <ScrollArea axis="both" viewportAs="ul" viewportClassName="git-modal-path-list">
              {target.discardPaths.slice(0, 5).map((path) => (
                <li key={path} title={path}>
                  {path}
                </li>
              ))}
            </ScrollArea>
            {target.discardPaths.length > 5 && (
              <p className="git-modal-note warn">
                {t('workbench:gitModals.hardResetDirtyMore', {
                  count: target.discardPaths.length - 5,
                })}
              </p>
            )}
          </>
        )}
      </div>
      <footer className="git-modal-foot">
        <button type="button" className="btn" data-modal-safe-action disabled={busy} onClick={handleClose}>
          {t('common:actions.cancel')}
        </button>
        {hasConflicts && onRefresh ? (
          <button type="button" className="btn primary" disabled={busy} onClick={onRefresh}>
            {busy ? <span className="spinner sm" /> : <RotateCcw size={13} />}
            {t('workbench:gitModals.refreshResetPreview')}
          </button>
        ) : (
          <button
            type="button"
            className="btn danger"
            disabled={busy || hasConflicts}
            onClick={onConfirm}
          >
            {busy ? <span className="spinner sm" /> : <RotateCcw size={13} />}
            {busy
              ? t('workbench:gitModals.executing')
              : isHard && target.discardPaths.length > 0
                ? t('workbench:gitModals.runHardResetDirty', { count: target.discardPaths.length })
                : t(isHard ? 'workbench:gitModals.runHardReset' : 'workbench:gitModals.runSoftReset')}
          </button>
        )}
      </footer>
    </dialog>
  );
}

/**
 * 推送失败弹窗（参考 dsh-git-panel PushFailModal）：
 * 提供「重试推送 / 撤销上次提交（Soft Reset）/ 关闭」三个出口；
 * 撤销进行中（busy === 'reset'）锁定关闭与按钮，防止连点误撤多个提交。
 */
export function PushFailModal({
  context,
  busy,
  undoError,
  onRetry,
  onReset,
  onCopyCommand,
  onClose,
}: {
  context: PushFailContext;
  busy: 'push' | 'reset' | null;
  undoError?: string | null;
  onRetry: () => void;
  onReset: () => void;
  onCopyCommand?: (command: string) => void;
  onClose: () => void;
}) {
  const { t } = useTranslation(['workbench', 'common', 'errors']);
  const ref = useRef<HTMLDialogElement>(null);
  const { requestClose } = useModalDialog(ref, {
    initialFocusSelector: '.git-modal-foot .btn.primary',
    contentSelector: '.git-modal-body, .git-modal-foot',
  });

  const locked = busy === 'reset';
  const handleClose = () => requestClose(onClose, () => !locked);
  const shortOid = context.commitOid ? context.commitOid.slice(0, 8) : '';
  const detail = pushFailDetailText(context, t);
  const outcomeUnknown = context.operation.state === 'push_outcome_unknown';

  return (
    <dialog
      ref={ref}
      tabIndex={-1}
      className="modal modal-sm git-modal push-fail-modal"
      aria-labelledby="push-fail-modal-title"
      onCancel={(event) => {
        event.preventDefault();
        handleClose();
      }}
      onClick={(event) => {
        if (event.target === event.currentTarget) handleClose();
      }}
    >
      <header className="git-modal-head">
        <h2 id="push-fail-modal-title">
          <AlertTriangle size={15} className="git-modal-warn-icon" />
          <span>
            {t(
              context.fromCommit
                ? 'workbench:gitModals.pushFailedAfterCommitTitle'
                : 'workbench:gitModals.pushFailedTitle',
            )}
          </span>
        </h2>
        <button
          className="icon-btn sm"
          aria-label={t('common:actions.close')}
          disabled={locked}
          onClick={handleClose}
        >
          <X size={15} />
        </button>
      </header>
      <div className="git-modal-body">
        <p className="git-modal-summary">
          {context.fromCommit
            ? t(
                shortOid
                  ? 'workbench:gitModals.pushFailedAfterCommitSummaryOid'
                  : 'workbench:gitModals.pushFailedAfterCommitSummary',
                { repo: context.repoName, branch: context.branchName, short: shortOid },
              )
            : t(
                shortOid
                  ? 'workbench:gitModals.pushFailedSummaryOid'
                  : 'workbench:gitModals.pushFailedSummary',
                { repo: context.repoName, branch: context.branchName, short: shortOid },
              )}
        </p>
        {context.noUpstream && (
          <p className="git-modal-note danger">{t('workbench:gitModals.noUpstreamNote')}</p>
        )}
        {outcomeUnknown && (
          <p className="git-modal-note warn">{t('workbench:gitModals.outcomeUnknownNote')}</p>
        )}
        {!context.fromCommit && context.aheadCount === 0 && context.commitOid && (
          <p className="git-modal-note warn">{t('workbench:gitModals.notAheadNote')}</p>
        )}
        <div className="git-modal-detail-wrap">
          {context.upstreamCommand && onCopyCommand && (
            <div className="git-modal-detail-bar">
              <span>{t('workbench:gitModals.diagnosticsHeader')}</span>
              <button
                type="button"
                className="tool-chip"
                onClick={() => onCopyCommand(context.upstreamCommand!)}
              >
                <Copy size={11} />
                {t('workbench:gitModals.copyCommand')}
              </button>
            </div>
          )}
          <ScrollArea viewportAs="pre" viewportClassName="git-modal-detail">
            {detail}
          </ScrollArea>
        </div>
        {undoError && <p className="git-modal-note danger">{undoError}</p>}
      </div>
      <footer className="git-modal-foot">
        <button type="button" className="btn primary" disabled={busy !== null} onClick={onRetry}>
          {busy === 'push' ? <span className="spinner sm" /> : <Upload size={13} />}
          {t(busy === 'push' ? 'workbench:gitModals.pushing' : 'workbench:gitModals.retryPush')}
        </button>
        {context.commitOid && (
          <button type="button" className="btn danger" disabled={busy !== null} onClick={onReset}>
            {busy === 'reset' ? <span className="spinner sm" /> : <RotateCcw size={13} />}
            {t(busy === 'reset' ? 'workbench:gitModals.undoing' : 'workbench:gitModals.undoLastCommit')}
          </button>
        )}
        <button type="button" className="btn" disabled={locked} onClick={handleClose}>
          {t('common:actions.close')}
        </button>
      </footer>
    </dialog>
  );
}
