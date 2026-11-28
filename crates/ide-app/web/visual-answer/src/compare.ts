// Layout for design comparisons. The agent states what is being compared
// (a control, a page section or a whole page) and, optionally, the design's
// natural size. Every design is also measured once rendered (the frames never
// run scripts), so a wrong size hint can't clip or pad it.

export type DesignScale = "control" | "section" | "page";
/** Side by side in a grid, or one full-width design at a time behind tabs. */
export type DesignLayout = "grid" | "focus";

export const DESIGN_SCALES: readonly DesignScale[] = ["control", "section", "page"];
export const DESIGN_HEIGHT_RANGE = { min: 60, max: 6000 } as const;
export const DESIGN_WIDTH_RANGE = { min: 320, max: 2560 } as const;

interface ScaleRule {
  /** Natural viewport width the design is laid out at; null fits the column. */
  viewport: number | null;
  /** Default natural height when the agent gives none. */
  height: number;
  /** Narrowest readable column before options move to rows. */
  minColumn: number;
  /** Tallest visible preview before it scrolls, docked and expanded. */
  docked: number;
  expanded: number;
}

const RULES: Record<DesignScale, ScaleRule> = {
  control: { viewport: null, height: 132, minColumn: 168, docked: 240, expanded: 360 },
  section: { viewport: 1024, height: 560, minColumn: 300, docked: 300, expanded: 560 },
  page: { viewport: 1280, height: 2000, minColumn: 300, docked: 320, expanded: 720 },
};

/** Column counts that never leave an orphan option on its own row. */
const COLUMN_CHOICES: Record<number, number[]> = { 2: [2, 1], 3: [3, 1], 4: [4, 2, 1] };

export const OPTION_GAP = 10;
/** Horizontal inset of a preview inside its option card (margins and border). */
export const STAGE_INSET = 14;
/** Below this scale a design side by side is too small to judge; show one at a time. */
export const READABLE_ZOOM = 0.6;
/** Room an expanded answer keeps for its padding, toolbar, option head and description. */
const EXPANDED_CHROME = 160;

/** A design's rendered size: its content height, and how wide it really is
 *  when laid out at its base width (wider than the base means it overflows). */
export interface DesignSize {
  width?: number;
  height?: number;
}

export interface ComparisonInput {
  count: number;
  /** Laid-out width of the options container; 0 before the first layout. */
  containerWidth: number;
  scale?: DesignScale;
  height?: number;
  width?: number;
  expanded: boolean;
  /** The answer's own visible height; only used expanded (docked height follows content). */
  viewportHeight?: number;
  layout?: DesignLayout;
  /** Show the design at 100% and scroll sideways instead of fitting the column. */
  actualSize?: boolean;
  measured?: DesignSize;
}

export interface ComparisonPlan {
  scale: DesignScale;
  layout: DesignLayout;
  columns: number;
  /** Width the design is laid out at before any measured overflow. */
  baseWidth: number;
  /** Width and height the design frame is laid out at. */
  frameWidth: number;
  frameHeight: number;
  /** CSS scale applied to the frame. */
  zoom: number;
  /** Scale that fits the frame's width to the column (1 when it already fits). */
  fitZoom: number;
  /** Size of the scaled design. */
  canvasWidth: number;
  canvasHeight: number;
  /** Width and height shown before the preview scrolls. */
  visibleWidth: number;
  visibleHeight: number;
  overflow: boolean;
  overflowX: boolean;
}

const FALLBACK_WIDTH = 640;

/** Saved preview scroll per option, in the design's own (unscaled) pixels so
 *  a position survives expand/dock and other zoom changes. */
export type StageScroll = Record<string, number>;

/** Keep only finite, non-negative positions for options in this revision. */
export function sanitizeStageScroll(value: unknown, optionIds: readonly string[]): StageScroll {
  if (!value || typeof value !== "object" || Array.isArray(value)) return {};
  const known = new Set(optionIds);
  const clean: StageScroll = {};
  for (const [id, top] of Object.entries(value as Record<string, unknown>)) {
    if (known.has(id) && typeof top === "number" && Number.isFinite(top) && top > 0) {
      clean[id] = Math.min(Math.round(top), DESIGN_HEIGHT_RANGE.max);
    }
  }
  return clean;
}

export function columnsFor(count: number, containerWidth: number, minColumn: number): number {
  const width = containerWidth > 0 ? containerWidth : FALLBACK_WIDTH;
  const choices = COLUMN_CHOICES[count] ?? [1];
  return choices.find((c) => (width - OPTION_GAP * (c - 1)) / c >= minColumn) ?? 1;
}

const clamp = (value: number, range: { min: number; max: number }) =>
  Math.min(range.max, Math.max(range.min, Math.round(value)));

/** Measured overflow widens a fixed-width design; a fluid one keeps its column. */
function frameWidthFor(base: number, fixed: boolean, measured: number | undefined): number {
  if (!fixed || !measured || measured <= base + 1) return base;
  return clamp(measured, DESIGN_WIDTH_RANGE);
}

/** A section or page takes its measured height. A control keeps at least its
 *  slot (it is centered there) and grows when its content is taller. */
function heightFor(scale: DesignScale, hint: number, measured: number | undefined): number {
  if (measured === undefined) return hint;
  return scale === "control" ? Math.max(hint, measured) : measured;
}

function visibleCap(rule: ScaleRule, input: ComparisonInput): number {
  if (!input.expanded) return rule.docked;
  // Expanded, a preview may use most of the answer's height, never less than the rule.
  const room = input.viewportHeight && input.viewportHeight > 0 ? input.viewportHeight - EXPANDED_CHROME : 0;
  return Math.max(rule.expanded, Math.floor(room));
}

export function planComparison(input: ComparisonInput): ComparisonPlan {
  const scale = input.scale ?? "control";
  const layout = input.layout ?? "grid";
  const rule = RULES[scale];
  const columns = layout === "focus" ? 1 : columnsFor(input.count, input.containerWidth, rule.minColumn);
  const width = input.containerWidth > 0 ? input.containerWidth : FALLBACK_WIDTH;
  const column = (width - OPTION_GAP * (columns - 1)) / columns;
  const inner = Math.max(80, Math.floor(column - STAGE_INSET));
  const viewport = input.width ?? rule.viewport;
  const baseWidth = viewport ?? inner;
  const frameWidth = frameWidthFor(baseWidth, viewport !== null, input.measured?.width);
  const frameHeight = clamp(heightFor(scale, input.height ?? rule.height, input.measured?.height), DESIGN_HEIGHT_RANGE);
  const fitZoom = viewport ? Math.min(1, inner / frameWidth) : 1;
  const zoom = input.actualSize ? 1 : fitZoom;
  const canvasWidth = Math.ceil(frameWidth * zoom);
  const canvasHeight = Math.ceil(frameHeight * zoom);
  const visibleHeight = Math.min(canvasHeight, visibleCap(rule, input));
  return {
    scale,
    layout,
    columns,
    baseWidth,
    frameWidth,
    frameHeight,
    zoom,
    fitZoom,
    canvasWidth,
    canvasHeight,
    visibleWidth: inner,
    visibleHeight,
    overflow: canvasHeight > visibleHeight + 1,
    overflowX: canvasWidth > inner + 1,
  };
}

/** Side by side while each design stays readable; otherwise one at a time at
 *  the full width. Controls are compared side by side unless one renders far
 *  taller than a control slot (a section sent at the wrong scale). */
export function defaultLayout(input: Omit<ComparisonInput, "layout" | "actualSize">, tallest = 0): DesignLayout {
  if ((input.scale ?? "control") === "control") return tallest > RULES.control.docked ? "focus" : "grid";
  const grid = planComparison({ ...input, layout: "grid" });
  return grid.columns > 1 && grid.zoom < READABLE_ZOOM ? "focus" : "grid";
}
