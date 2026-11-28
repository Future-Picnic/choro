import { useCallback, useLayoutEffect, useRef, useState } from "react";
import type { ComparisonPlan, DesignSize } from "../compare";
import { useAnswer } from "../context";
import type { VisualOption } from "../types";

// Each design renders in a sandboxed frame that never runs scripts: the
// sandbox has no allow-scripts and the frame's own policy has no script-src.
// It may keep this document's origin only so its rendered size can be read;
// with scripts off it can't act on that origin, reach the network, submit
// forms or navigate this page.
const FRAME_POLICY =
  "default-src 'none'; style-src 'unsafe-inline'; img-src data:; font-src data:; form-action 'none'; base-uri 'none'";
const FONT = `font:13px/1.4 -apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif`;

/** A frame re-measures only a few times, so a design sized from the viewport
 *  (for example `110vh`) can't keep growing its own frame. */
const MAX_MEASURES = 4;

// The frame itself never scrolls (it can't receive the pointer, so its own
// scrollbar would be unusable). It is sized to the design; the preview around
// it scrolls in this document instead. A control is centered in its slot; a
// section or page flows from the top-left like a real page. Every design is
// measured once rendered, so one taller than its hint (or sent at the wrong
// scale, such as a hero compared as a control) grows instead of being clipped.
export function designDocument(html: string, background: string, foreground: string, centered = true): string {
  const layout = centered
    ? `html,body{margin:0;min-height:100%;overflow:hidden}body{display:grid;place-items:center;min-height:100vh;background:${background};color:${foreground};${FONT}}`
    : `html{background:${background}}html,body{margin:0;overflow:hidden}body{color:${foreground};${FONT}}`;
  const head = `<meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="${FRAME_POLICY}"><style>${layout}</style>`;
  const lower = html.toLowerCase();
  const headAt = lower.indexOf("<head");
  if (headAt >= 0) {
    const close = html.indexOf(">", headAt);
    if (close >= 0) return html.slice(0, close + 1) + head + html.slice(close + 1);
  }
  return `<!doctype html><html><head>${head}</head><body>${html}</body></html>`;
}

/** Breathing room kept around a centered control's content. */
const CONTROL_PADDING = 16;

/** The rendered size of a loaded design, or null when it can't be read. A
 *  centered control's body fills its frame, so only its content is measured;
 *  otherwise the frame could never shrink back after a wider reflow. */
export function measureDesign(frame: HTMLIFrameElement, centered = false): DesignSize | null {
  try {
    const doc = frame.contentDocument;
    const body = doc?.body;
    if (!doc || !body || doc.readyState !== "complete") return null;
    const range = doc.createRange();
    range.selectNodeContents(body);
    const contents = range.getBoundingClientRect();
    const height = centered
      ? contents.height + CONTROL_PADDING * 2
      : Math.max(contents.bottom, body.scrollHeight, body.getBoundingClientRect().bottom);
    const width = Math.max(contents.right, doc.documentElement.scrollWidth);
    if (!(height > 0) || !(width > 0)) return null;
    return { width: Math.ceil(width), height: Math.ceil(height) };
  } catch {
    // Not readable (no layout, or a host without same-origin frames): keep the hint.
    return null;
  }
}

interface StageProps {
  option: VisualOption;
  plan: ComparisonPlan;
  stage: string;
  ink: string;
  register: (element: HTMLDivElement | null) => void;
  onMeasure: (size: DesignSize, atBaseWidth: boolean) => void;
}

function useMeasure(plan: ComparisonPlan, onMeasure: StageProps["onMeasure"]) {
  const frame = useRef<HTMLIFrameElement | null>(null);
  const count = useRef(0);
  const measure = useCallback(() => {
    const element = frame.current;
    if (!element || count.current >= MAX_MEASURES) return;
    const size = measureDesign(element, plan.scale === "control");
    if (!size) return;
    const atBase = plan.frameWidth === plan.baseWidth;
    const grew = Math.abs((size.height ?? 0) - plan.frameHeight) >= 2 || (atBase && (size.width ?? 0) > plan.frameWidth + 1);
    if (!grew) return;
    count.current += 1;
    onMeasure(size, atBase);
  }, [plan.scale, plan.frameWidth, plan.baseWidth, plan.frameHeight, onMeasure]);

  // A width change reflows the design: read it again once laid out.
  useLayoutEffect(measure, [plan.frameWidth]); // eslint-disable-line react-hooks/exhaustive-deps

  const onLoad = () => {
    measure();
    frame.current?.contentDocument?.fonts?.ready.then(measure, () => undefined);
  };
  return { frame, onLoad };
}

/** One design preview. Taller or wider than its slot, it scrolls here with a
 *  visible scrollbar and a quiet cue; the frame stays inert so a click still
 *  selects. Its position is saved in design pixels and restored after every
 *  layout (first mount, expand/dock), clamped to what the preview can show. */
export function DesignStage({ option, plan, stage, ink, register, onMeasure }: StageProps) {
  const answer = useAnswer();
  const viewport = useRef<HTMLDivElement | null>(null);
  const { frame, onLoad } = useMeasure(plan, onMeasure);
  // The position this component last set; the scroll event it causes (and
  // any clamp from a smaller layout) is not a user scroll and is not saved.
  const applied = useRef<number | null>(null);
  const [atEnd, setAtEnd] = useState(false);
  const updateCue = (el: HTMLDivElement) => setAtEnd(el.scrollTop + el.clientHeight >= el.scrollHeight - 2);

  useLayoutEffect(() => {
    const el = viewport.current;
    if (!el) return;
    const max = Math.max(0, plan.canvasHeight - plan.visibleHeight);
    const top = Math.min(max, Math.round(answer.stageScroll(option.id) * plan.zoom));
    el.scrollTop = top;
    applied.current = el.scrollTop;
    // From the plan: the DOM may not have laid out the new geometry yet.
    setAtEnd(top >= max - 2);
    // Restore only when the preview's geometry changes, never on a re-render.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [option.id, plan.canvasHeight, plan.visibleHeight, plan.zoom]);

  const onScroll = () => {
    const el = viewport.current;
    if (!el) return;
    updateCue(el);
    if (applied.current !== null && Math.abs(el.scrollTop - applied.current) < 1) return;
    applied.current = null;
    answer.setStageScroll(option.id, el.scrollTop / (plan.zoom || 1));
  };
  const classes = ["va-stage", plan.overflow && "va-stage-scrolls", plan.overflowX && "va-stage-wide"];
  return (
    <div className={classes.filter(Boolean).join(" ")}>
      <div
        ref={(el) => {
          viewport.current = el;
          register(el);
        }}
        className="va-stage-viewport"
        style={{ height: plan.visibleHeight }}
        onScroll={onScroll}
      >
        <div className="va-stage-canvas" style={{ width: plan.canvasWidth, height: plan.canvasHeight }}>
          <iframe
            ref={frame}
            className="va-option-stage"
            title={`${option.title} preview`}
            sandbox="allow-same-origin"
            referrerPolicy="no-referrer"
            loading="lazy"
            tabIndex={-1}
            aria-hidden="true"
            onLoad={onLoad}
            style={{
              width: plan.frameWidth,
              height: plan.frameHeight,
              transform: plan.zoom !== 1 ? `scale(${plan.zoom})` : undefined,
            }}
            srcDoc={designDocument(option.html, stage, ink, plan.scale === "control")}
          />
        </div>
      </div>
      {plan.overflow && !atEnd && (
        <span className="va-stage-more" aria-hidden="true">
          Scroll for more
        </span>
      )}
    </div>
  );
}
