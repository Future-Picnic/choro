import { describe, expect, it } from "vitest";
import { columnsFor, defaultLayout, planComparison, sanitizeStageScroll } from "./compare";

describe("design comparison layout", () => {
  it("keeps compact controls side by side and sized to the design, not a fixed slot", () => {
    const plan = planComparison({ count: 4, containerWidth: 900, expanded: false });
    expect(plan.scale).toBe("control");
    expect(plan.columns).toBe(4);
    expect(plan.zoom).toBe(1);
    expect(plan.visibleHeight).toBe(132);
    expect(plan.overflow).toBe(false);
  });

  it("never leaves an orphan option on its own row", () => {
    expect(columnsFor(4, 500, 168)).toBe(2);
    expect(columnsFor(3, 500, 168)).toBe(1);
    expect(columnsFor(3, 560, 168)).toBe(3);
    expect(columnsFor(2, 300, 168)).toBe(1);
  });

  it("puts two hero sections side by side when readable and in rows when not", () => {
    const wide = planComparison({ count: 2, containerWidth: 900, scale: "section", height: 640, expanded: false });
    expect(wide.columns).toBe(2);
    expect(wide.frameWidth).toBe(1024);
    expect(wide.zoom).toBeLessThan(1);
    expect(wide.canvasHeight).toBe(Math.ceil(640 * wide.zoom));
    const narrow = planComparison({ count: 2, containerWidth: 560, scale: "section", expanded: false });
    expect(narrow.columns).toBe(1);
    const three = planComparison({ count: 3, containerWidth: 800, scale: "section", expanded: false });
    expect(three.columns).toBe(1);
  });

  it("scrolls a full page inside its preview and gives it more room expanded", () => {
    const docked = planComparison({ count: 2, containerWidth: 900, scale: "page", expanded: false });
    expect(docked.overflow).toBe(true);
    expect(docked.visibleHeight).toBe(320);
    const expanded = planComparison({
      count: 2,
      containerWidth: 1400,
      scale: "page",
      expanded: true,
      viewportHeight: 1000,
    });
    expect(expanded.visibleHeight).toBe(840);
    expect(expanded.overflow).toBe(true);
  });

  it("honours an explicit layout width such as a phone screen", () => {
    const phone = planComparison({ count: 2, containerWidth: 900, scale: "page", width: 390, height: 844, expanded: false });
    expect(phone.frameWidth).toBe(390);
    expect(phone.zoom).toBe(1);
    expect(phone.visibleHeight).toBe(320);
  });

  it("keeps saved preview scroll only for this revision's options and sane values", () => {
    const saved = { a: 120.4, b: -3, c: Number.NaN, gone: 50, d: "12", e: 1e9 };
    expect(sanitizeStageScroll(saved, ["a", "b", "c", "d", "e"])).toEqual({ a: 120, e: 6000 });
    expect(sanitizeStageScroll([1, 2], ["0"])).toEqual({});
    expect(sanitizeStageScroll(null, ["a"])).toEqual({});
  });

  it("shows designs one at a time when side by side would shrink them below a readable scale", () => {
    expect(defaultLayout({ count: 4, containerWidth: 900, expanded: false })).toBe("grid");
    expect(defaultLayout({ count: 2, containerWidth: 1100, scale: "section", expanded: true })).toBe("focus");
    expect(defaultLayout({ count: 2, containerWidth: 2400, scale: "section", expanded: true })).toBe("grid");
    // Already in rows: each design has the full width anyway.
    expect(defaultLayout({ count: 3, containerWidth: 800, scale: "section", expanded: false })).toBe("grid");
    expect(defaultLayout({ count: 2, containerWidth: 900, scale: "page", width: 390, expanded: false })).toBe("grid");
  });

  it("gives a focused design the full width and, expanded, nearly the full height", () => {
    const focus = planComparison({
      count: 2,
      containerWidth: 1100,
      scale: "section",
      height: 900,
      layout: "focus",
      expanded: true,
      viewportHeight: 1000,
    });
    expect(focus.columns).toBe(1);
    expect(focus.zoom).toBe(1);
    expect(focus.visibleWidth).toBe(1086);
    expect(focus.visibleHeight).toBe(840);
    expect(focus.overflow).toBe(true);
  });

  it("shows 100% with sideways overflow instead of fitting", () => {
    const actual = planComparison({ count: 2, containerWidth: 700, scale: "page", actualSize: true, expanded: false });
    expect(actual.zoom).toBe(1);
    expect(actual.fitZoom).toBeLessThan(1);
    expect(actual.canvasWidth).toBe(1280);
    expect(actual.overflowX).toBe(true);
    const fit = planComparison({ count: 2, containerWidth: 700, scale: "page", expanded: false });
    expect(fit.overflowX).toBe(false);
  });

  it("follows the measured design over the hint, within the supported range", () => {
    const measured = planComparison({
      count: 2,
      containerWidth: 1038,
      scale: "section",
      height: 180,
      layout: "focus",
      expanded: false,
      measured: { width: 1200, height: 260 },
    });
    expect(measured.frameWidth).toBe(1200);
    expect(measured.baseWidth).toBe(1024);
    expect(measured.frameHeight).toBe(260);
    expect(measured.zoom).toBeCloseTo(1024 / 1200);
    // Narrower content never shrinks a fixed layout width, and sizes are clamped.
    const clamped = planComparison({
      count: 2,
      containerWidth: 900,
      scale: "page",
      expanded: false,
      measured: { width: 800, height: 99999 },
    });
    expect(clamped.frameWidth).toBe(1280);
    expect(clamped.frameHeight).toBe(6000);
    // Controls fit their column whatever is measured, and only grow past their slot.
    const control = planComparison({ count: 2, containerWidth: 600, expanded: false, measured: { width: 2000 } });
    expect(control.frameWidth).toBe(281);
    const short = planComparison({ count: 2, containerWidth: 600, expanded: false, measured: { height: 70 } });
    expect(short.frameHeight).toBe(132);
    const tall = planComparison({ count: 2, containerWidth: 600, expanded: false, measured: { height: 412 } });
    expect(tall.frameHeight).toBe(412);
  });

  it("shows a control that renders far taller than its slot one at a time", () => {
    expect(defaultLayout({ count: 2, containerWidth: 1000, expanded: false }, 200)).toBe("grid");
    expect(defaultLayout({ count: 2, containerWidth: 1000, expanded: false }, 412)).toBe("focus");
  });

  it("lays out before the first measurement without collapsing", () => {
    const plan = planComparison({ count: 4, containerWidth: 0, expanded: false });
    expect(plan.columns).toBe(2);
    expect(plan.frameWidth).toBeGreaterThan(80);
  });
});
