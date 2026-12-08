import { describe, expect, it } from 'vitest';
import {
  MIN_THUMB_SIZE,
  OVERFLOW_EPSILON,
  TRACK_CORNER_GAP,
  TRACK_INSET,
  computeScrollFromDelta,
  computeScrollbarMetrics,
  computeScrollShadows,
  computeTrackSize,
} from '../src/scrollbar';

describe('computeScrollbarMetrics', () => {
  it('returns needed=false when content fits or differs within epsilon', () => {
    expect(
      computeScrollbarMetrics({
        viewportSize: 300,
        scrollSize: 300,
        scrollOffset: 0,
        trackSize: 296,
      }),
    ).toEqual({
      needed: false,
      thumbSize: 0,
      thumbOffset: 0,
      maxScroll: 0,
      maxThumbOffset: 0,
    });

    expect(
      computeScrollbarMetrics({
        viewportSize: 300,
        scrollSize: 300 + OVERFLOW_EPSILON,
        scrollOffset: 0,
        trackSize: 296,
      }).needed,
    ).toBe(false);
  });

  it('computes proportional thumb size and exact top/bottom alignment', () => {
    const top = computeScrollbarMetrics({
      viewportSize: 200,
      scrollSize: 800,
      scrollOffset: 0,
      trackSize: 200,
    });
    expect(top.needed).toBe(true);
    expect(top.thumbSize).toBe(50);
    expect(top.maxScroll).toBe(600);
    expect(top.maxThumbOffset).toBe(150);
    expect(top.thumbOffset).toBe(0);

    const mid = computeScrollbarMetrics({
      viewportSize: 200,
      scrollSize: 800,
      scrollOffset: 300,
      trackSize: 200,
    });
    expect(mid.thumbOffset).toBe(75);

    const bottom = computeScrollbarMetrics({
      viewportSize: 200,
      scrollSize: 800,
      scrollOffset: 600,
      trackSize: 200,
    });
    expect(bottom.thumbOffset).toBe(150);
  });

  it('enforces minimum thumb size for very long scroll content', () => {
    const metrics = computeScrollbarMetrics({
      viewportSize: 400,
      scrollSize: 40000,
      scrollOffset: 39600,
      trackSize: 396,
    });
    expect(metrics.needed).toBe(true);
    expect(metrics.thumbSize).toBe(MIN_THUMB_SIZE);
    expect(metrics.thumbOffset).toBe(396 - MIN_THUMB_SIZE);
  });

  it('caps minimum thumb size proportionally on compact tracks', () => {
    const metrics = computeScrollbarMetrics({
      viewportSize: 40,
      scrollSize: 4000,
      scrollOffset: 0,
      trackSize: 36,
    });
    expect(metrics.needed).toBe(true);
    expect(metrics.thumbSize).toBe(16);
    expect(metrics.thumbSize).toBeLessThan(36);
  });

  it('clamps overscrolled rubber-band offsets cleanly inside track bounds', () => {
    const overscrollTop = computeScrollbarMetrics({
      viewportSize: 200,
      scrollSize: 600,
      scrollOffset: -40,
      trackSize: 196,
    });
    expect(overscrollTop.thumbOffset).toBe(0);

    const overscrollBottom = computeScrollbarMetrics({
      viewportSize: 200,
      scrollSize: 600,
      scrollOffset: 500,
      trackSize: 196,
    });
    expect(overscrollBottom.thumbOffset).toBe(overscrollBottom.maxThumbOffset);
  });
});

describe('computeTrackSize', () => {
  it('subtracts track insets and opposite scrollbar corner gap', () => {
    expect(computeTrackSize(300, false)).toBe(300 - TRACK_INSET * 2);
    expect(computeTrackSize(300, true)).toBe(300 - TRACK_INSET * 2 - TRACK_CORNER_GAP);
    expect(computeTrackSize(2, true)).toBe(0);
  });
});

describe('drag scroll mapping', () => {
  const metrics = computeScrollbarMetrics({
    viewportSize: 200,
    scrollSize: 1000,
    scrollOffset: 200,
    trackSize: 200,
  });

  it('maps pointer drag delta linearly to scrollTop and clamps at bounds', () => {
    // thumbSize = 40, maxThumbOffset = 160, maxScroll = 800 => 1px thumb = 5px scroll
    expect(computeScrollFromDelta(200, 20, metrics)).toBe(300);
    expect(computeScrollFromDelta(200, -100, metrics)).toBe(0);
    expect(computeScrollFromDelta(200, 500, metrics)).toBe(800);
  });
});

describe('computeScrollShadows', () => {
  it('reports no shadows when content does not overflow', () => {
    expect(computeScrollShadows(0, 200, 200)).toEqual({ top: false, bottom: false });
  });

  it('reports top and bottom shadows accurately across scroll positions', () => {
    expect(computeScrollShadows(0, 600, 200)).toEqual({ top: false, bottom: true });
    expect(computeScrollShadows(120, 600, 200)).toEqual({ top: true, bottom: true });
    expect(computeScrollShadows(400, 600, 200)).toEqual({ top: true, bottom: false });
  });
});
