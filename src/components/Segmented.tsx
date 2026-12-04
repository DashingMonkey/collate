import { useLayoutEffect, useRef, type HTMLAttributes, type ReactNode } from 'react';
import { applyFloatingIndicator, isKeyboardModality } from '../motion';

/**
 * 分段控件容器：贴合激活项真实盒子的浮动胶囊指示器（对标 Mantine FloatingIndicator / Base UI），
 * 完整保留阴影与圆角；首次挂载与尺寸变化静默就位，仅在切换选项时平滑过渡。
 */
export function Segmented({
  className = '',
  children,
  ...rest
}: HTMLAttributes<HTMLDivElement> & { children: ReactNode }) {
  const rootRef = useRef<HTMLDivElement>(null);
  const thumbRef = useRef<HTMLSpanElement>(null);
  const prevActiveRef = useRef<HTMLElement | null>(null);

  useLayoutEffect(() => {
    const root = rootRef.current;
    const thumb = thumbRef.current;
    if (!root || !thumb) return;

    const sync = (animate: boolean) => {
      const active = root.querySelector<HTMLElement>(':scope > button.active');
      const prev = prevActiveRef.current;
      applyFloatingIndicator(thumb, prev, active, {
        animate: animate && Boolean(prev && prev.isConnected && active && prev !== active),
        viaKeyboard: isKeyboardModality(),
      });
      prevActiveRef.current = active;
    };

    const resizeObserver =
      typeof ResizeObserver !== 'undefined' ? new ResizeObserver(() => sync(false)) : null;
    const observeChildren = () => {
      if (!resizeObserver) return;
      resizeObserver.disconnect();
      resizeObserver.observe(root);
      for (const child of root.children) {
        if (child !== thumb) resizeObserver.observe(child);
      }
    };

    observeChildren();
    sync(false);

    const mutationObserver =
      typeof MutationObserver !== 'undefined'
        ? new MutationObserver((records) => {
            if (records.some((record) => record.type === 'childList')) {
              observeChildren();
            }
            sync(true);
          })
        : null;
    mutationObserver?.observe(root, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ['class'],
    });

    return () => {
      resizeObserver?.disconnect();
      mutationObserver?.disconnect();
    };
  }, []);

  return (
    <div ref={rootRef} className={`segmented has-thumb ${className}`.trim()} {...rest}>
      <span ref={thumbRef} className="segmented-thumb" aria-hidden="true" />
      {children}
    </div>
  );
}
