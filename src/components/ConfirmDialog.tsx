import { useEffect, useId, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { AlertTriangle, X } from 'lucide-react';
import { useModalDialog } from '../dialog';

export interface ConfirmDialogOptions {
  title?: string;
  message: string;
  confirmLabel?: string;
  cancelLabel?: string;
  tone?: 'danger' | 'warning' | 'default';
}

interface PendingConfirm {
  id: number;
  options: ConfirmDialogOptions;
  resolve: (confirmed: boolean) => void;
}

type Listener = (current: PendingConfirm | null) => void;

const queue: PendingConfirm[] = [];
const listeners = new Set<Listener>();
let nextConfirmId = 1;

function emitCurrent(): void {
  const current = queue[0] ?? null;
  for (const listener of listeners) {
    listener(current);
  }
}

function settleCurrent(confirmed: boolean): void {
  const finished = queue.shift();
  emitCurrent();
  finished?.resolve(confirmed);
}

/**
 * 应用内异步确认弹窗，替代浏览器原生 `window.confirm()`：
 * - 在 macOS Tauri WKWebView 下 `window.confirm()` 默认静默返回 `false`，此封装基于原生
 *   `<dialog>` Top-Layer，跨平台表现一致且自动堆叠在任意现有弹窗之上；
 * - 连续调用时按队列顺序弹出，关闭/Esc/遮罩点击统一解析为 `false`。
 */
export function confirmDialog(options: ConfirmDialogOptions): Promise<boolean> {
  return new Promise<boolean>((resolve) => {
    queue.push({
      id: nextConfirmId++,
      options,
      resolve,
    });
    if (queue.length === 1) {
      emitCurrent();
    }
  });
}

function ConfirmDialogView({
  item,
  onSettle,
}: {
  item: PendingConfirm;
  onSettle: (confirmed: boolean) => void;
}) {
  const { t } = useTranslation('common');
  const titleId = useId();
  const ref = useRef<HTMLDialogElement>(null);
  const settledRef = useRef(false);
  const { requestClose } = useModalDialog(ref, {
    initialFocusSelector: '[data-modal-safe-action]',
    contentSelector: '.git-modal-body, .git-modal-foot',
  });

  const finish = (confirmed: boolean) => {
    if (settledRef.current) return;
    settledRef.current = true;
    requestClose(() => onSettle(confirmed));
  };

  const { title, message, confirmLabel, cancelLabel, tone = 'danger' } = item.options;
  const resolvedTitle = title || t('confirm.title');
  const resolvedConfirm = confirmLabel || t('actions.confirm');
  const resolvedCancel = cancelLabel || t('actions.cancel');
  const confirmBtnClass = tone === 'danger' ? 'btn danger' : 'btn primary';

  return (
    <dialog
      ref={ref}
      tabIndex={-1}
      className="modal modal-sm git-modal confirm-modal"
      aria-labelledby={titleId}
      onCancel={(event) => {
        event.preventDefault();
        finish(false);
      }}
      onClick={(event) => {
        if (event.target === event.currentTarget) finish(false);
      }}
    >
      <header className="git-modal-head">
        <h2 id={titleId}>
          {tone !== 'default' && (
            <AlertTriangle
              size={15}
              className={tone === 'danger' ? 'confirm-modal-danger-icon' : 'git-modal-warn-icon'}
            />
          )}
          <span>{resolvedTitle}</span>
        </h2>
        <button
          type="button"
          className="icon-btn sm"
          aria-label={t('actions.close')}
          onClick={() => finish(false)}
        >
          <X size={15} />
        </button>
      </header>
      <div className="git-modal-body">
        <p className="git-modal-summary confirm-modal-message">{message}</p>
      </div>
      <footer className="git-modal-foot">
        <button type="button" className="btn" data-modal-safe-action onClick={() => finish(false)}>
          {resolvedCancel}
        </button>
        <button type="button" className={confirmBtnClass} onClick={() => finish(true)}>
          {resolvedConfirm}
        </button>
      </footer>
    </dialog>
  );
}

/** 全局确认弹窗宿主，在 App 根部挂载一次即可承载所有 `confirmDialog()` 调用。 */
export function ConfirmDialogHost() {
  const [current, setCurrent] = useState<PendingConfirm | null>(() => queue[0] ?? null);

  useEffect(() => {
    listeners.add(setCurrent);
    setCurrent(queue[0] ?? null);
    return () => {
      listeners.delete(setCurrent);
    };
  }, []);

  if (!current) return null;
  return <ConfirmDialogView key={current.id} item={current} onSettle={settleCurrent} />;
}
