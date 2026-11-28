import {
  Fragment,
  useCallback,
  useEffect,
  useRef,
  useState,
  type HTMLAttributes,
  type KeyboardEvent,
} from "react";
import {
  defaultLayout,
  planComparison,
  type ComparisonPlan,
  type DesignLayout,
  type DesignScale,
  type DesignSize,
} from "../compare";
import { useAnswer } from "../context";
import type { VisualOption } from "../types";
import { DesignStage } from "./DesignStage";
import { Problem } from "./Problem";

/** Laid-out width of an element, following resizes where the platform can. */
function useWidth<T extends HTMLElement>() {
  const ref = useRef<T>(null);
  const [width, setWidth] = useState(0);
  useEffect(() => {
    const element = ref.current;
    if (!element) return;
    setWidth(element.clientWidth);
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => setWidth(element.clientWidth));
    observer.observe(element);
    return () => observer.disconnect();
  }, []);
  return [ref, width] as const;
}

function useWindowHeight(active: boolean): number {
  const [height, setHeight] = useState(() => window.innerHeight);
  useEffect(() => {
    if (!active) return;
    const update = () => setHeight(window.innerHeight);
    update();
    window.addEventListener("resize", update);
    return () => window.removeEventListener("resize", update);
  }, [active]);
  return height;
}

/** Rendered sizes per option. Width is only taken from a design laid out at
 *  its base width, so widening the frame can't feed back into its own width. */
function useMeasurements() {
  const [measured, setMeasured] = useState<Record<string, DesignSize>>({});
  const record = useCallback((id: string, size: DesignSize, atBaseWidth: boolean) => {
    setMeasured((previous) => {
      const old = previous[id];
      const next = { height: size.height, width: atBaseWidth ? size.width : old?.width };
      if (old && old.height === next.height && old.width === next.width) return previous;
      return { ...previous, [id]: next };
    });
  }, []);
  return [measured, record] as const;
}

const PAGE_KEYS: Record<string, number> = { PageDown: 1, PageUp: -1 };
const ARROW_KEYS: Record<string, number> = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 };

interface CardProps {
  option: VisualOption;
  plan: ComparisonPlan;
  checked: boolean;
  stage: string;
  ink: string;
  a11y: HTMLAttributes<HTMLDivElement>;
  onChoose: () => void;
  onKeyDown: (event: KeyboardEvent<HTMLDivElement>) => void;
  register: (element: HTMLDivElement | null) => void;
  onMeasure: (size: DesignSize, atBaseWidth: boolean) => void;
}

function OptionCard({ option, plan, checked, stage, ink, a11y, onChoose, onKeyDown, register, onMeasure }: CardProps) {
  return (
    <div
      {...a11y}
      aria-keyshortcuts={plan.overflow ? "PageDown PageUp" : undefined}
      className={`va-option${checked ? " va-option-selected" : ""}`}
      data-option={option.id}
      onClick={onChoose}
      onKeyDown={onKeyDown}
    >
      <div className="va-option-head">
        <span className="va-option-title">{option.title}</span>
        <span className="va-radio" aria-hidden="true" />
      </div>
      <DesignStage
        key={option.id}
        option={option}
        plan={plan}
        stage={stage}
        ink={ink}
        register={register}
        onMeasure={onMeasure}
      />
      {option.description && <p className="va-option-description">{option.description}</p>}
    </div>
  );
}

interface ToolbarProps {
  options: VisualOption[];
  layout: DesignLayout;
  shownId: string;
  selectedId: string | null;
  actualSize: boolean | null;
  onLayout: (layout: DesignLayout) => void;
  onShow: (id: string) => void;
  onActualSize: (actual: boolean) => void;
}

function Segmented<T extends string | boolean>(props: {
  label: string;
  value: T;
  items: { value: T; label: string }[];
  onChange: (value: T) => void;
}) {
  return (
    <div className="va-segmented" role="group" aria-label={props.label}>
      {props.items.map((item) => (
        <button
          key={String(item.value)}
          type="button"
          className="va-segment"
          aria-pressed={item.value === props.value}
          onClick={() => props.onChange(item.value)}
        >
          {item.label}
        </button>
      ))}
    </div>
  );
}

/** Tabs pick which design is shown; choosing one is still done on its card. */
function Toolbar({ options, layout, shownId, selectedId, actualSize, onLayout, onShow, onActualSize }: ToolbarProps) {
  const tabs = useRef<HTMLDivElement>(null);
  const onTabKey = (event: KeyboardEvent<HTMLButtonElement>, index: number) => {
    const step = ARROW_KEYS[event.key];
    if (!step) return;
    event.preventDefault();
    const next = (index + step + options.length) % options.length;
    onShow(options[next].id);
    tabs.current?.querySelectorAll<HTMLElement>("[role=tab]")[next]?.focus();
  };
  return (
    <div className="va-options-bar">
      {layout === "focus" ? (
        <div ref={tabs} className="va-tabs" role="tablist" aria-label="Design alternatives">
          {options.map((option, index) => {
            const shown = option.id === shownId;
            return (
              <button
                key={option.id}
                type="button"
                role="tab"
                className="va-tab"
                aria-selected={shown}
                tabIndex={shown ? 0 : -1}
                onClick={() => onShow(option.id)}
                onKeyDown={(event) => onTabKey(event, index)}
              >
                <span className="va-tab-title">{option.title}</span>
                {option.id === selectedId && <span className="va-tab-chosen">Chosen</span>}
              </button>
            );
          })}
        </div>
      ) : (
        <span className="va-options-count">{options.length} alternatives</span>
      )}
      <div className="va-options-controls">
        <Segmented
          label="Layout"
          value={layout}
          items={[
            { value: "grid", label: "Side by side" },
            { value: "focus", label: "One at a time" },
          ]}
          onChange={onLayout}
        />
        {actualSize !== null && (
          <Segmented
            label="Zoom"
            value={actualSize}
            items={[
              { value: false, label: "Fit" },
              { value: true, label: "100%" },
            ]}
            onChange={onActualSize}
          />
        )}
      </div>
    </div>
  );
}

export interface DesignOptionsProps {
  scale?: DesignScale;
  height?: number;
  width?: number;
}

export function DesignOptionsView({ scale, height, width }: DesignOptionsProps) {
  const answer = useAnswer();
  const [wrap, containerWidth] = useWidth<HTMLDivElement>();
  const windowHeight = useWindowHeight(answer.expanded);
  const stages = useRef(new Map<string, HTMLDivElement>());
  const [measured, record] = useMeasurements();
  const [chosenLayout, setLayout] = useState<DesignLayout | null>(null);
  const [actualSize, setActualSize] = useState(false);
  const [viewed, setViewed] = useState<string | null>(null);
  const tallest = useRef(0);
  const options = answer.document.options;
  if (options.length < 2) return <Problem text="Design choices need two to four alternatives." />;

  const base = {
    count: options.length,
    containerWidth,
    scale,
    height,
    width,
    expanded: answer.expanded,
    viewportHeight: windowHeight,
  };
  // Sticky: a design measured tall side by side is shorter once shown wider,
  // which must not flip the layout back and forth.
  const measuredTallest = Math.max(0, ...Object.values(measured).map((size) => size.height ?? 0));
  tallest.current = Math.max(tallest.current, measuredTallest);
  const layout = chosenLayout ?? defaultLayout(base, tallest.current);
  const plans = new Map(
    options.map((o) => [o.id, planComparison({ ...base, layout, actualSize, measured: measured[o.id] })]),
  );
  const canZoom = [...plans.values()].some((plan) => plan.fitZoom < 0.99);
  const selected = answer.selectedOptionId;
  const shownId = options.find((o) => o.id === viewed)?.id ?? selected ?? options[0].id;
  const styles = getComputedStyle(document.documentElement);
  const stage = styles.getPropertyValue("--va-stage").trim() || "#fff";
  const ink = styles.getPropertyValue("--va-t1").trim() || "#000";

  const choose = (option: VisualOption) => {
    if (!answer.readOnly) answer.select(option.id);
  };
  const scrollPage = (option: VisualOption, page: number, event: KeyboardEvent) => {
    // Read a tall design from the keyboard without changing the selection.
    const viewport = stages.current.get(option.id);
    if (!viewport) return;
    event.preventDefault();
    viewport.scrollBy({ top: page * Math.max(40, viewport.clientHeight * 0.8) });
  };
  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>, index: number) => {
    const option = options[index];
    const step = ARROW_KEYS[event.key];
    const page = PAGE_KEYS[event.key];
    if (event.key === " " || event.key === "Enter") {
      event.preventDefault();
      choose(option);
    } else if (page) {
      scrollPage(option, page, event);
    } else if (step && layout === "focus") {
      // One at a time, arrows browse the designs without choosing one.
      event.preventDefault();
      setViewed(options[(index + step + options.length) % options.length].id);
    } else if (step) {
      event.preventDefault();
      const next = (index + step + options.length) % options.length;
      wrap.current?.querySelectorAll<HTMLElement>("[role=radio]")[next]?.focus();
      choose(options[next]);
    }
  };
  const card = (option: VisualOption, index: number, a11y: HTMLAttributes<HTMLDivElement>) => (
    <OptionCard
      option={option}
      plan={plans.get(option.id)!}
      checked={option.id === selected}
      stage={stage}
      ink={ink}
      a11y={a11y}
      onChoose={() => choose(option)}
      onKeyDown={(event) => onKeyDown(event, index)}
      register={(element) => {
        if (element) stages.current.set(option.id, element);
        else stages.current.delete(option.id);
      }}
      onMeasure={(size, atBaseWidth) => record(option.id, size, atBaseWidth)}
    />
  );
  const shownIndex = options.findIndex((o) => o.id === shownId);
  const shown = options[shownIndex];
  const focusIndex = Math.max(0, options.findIndex((o) => o.id === selected));
  const overflow = [...plans.values()].some((plan) => plan.overflow);
  const firstPlan = plans.get(options[0].id)!;

  return (
    <div ref={wrap} className="va-options-wrap">
      <Toolbar
        options={options}
        layout={layout}
        shownId={shownId}
        selectedId={selected}
        actualSize={canZoom ? actualSize : null}
        onLayout={setLayout}
        onShow={setViewed}
        onActualSize={setActualSize}
      />
      {layout === "focus" ? (
        <div className="va-options-focus" role="tabpanel" aria-label={shown.title}>
          {card(shown, shownIndex, {
            role: "button",
            "aria-pressed": shown.id === selected,
            "aria-label": `Choose ${shown.title}. ${shown.description}`,
            "aria-disabled": answer.readOnly || undefined,
            tabIndex: 0,
          })}
        </div>
      ) : (
        <div
          className={`va-options va-options-${firstPlan.scale}`}
          style={{ gridTemplateColumns: `repeat(${firstPlan.columns}, minmax(0, 1fr))` }}
          role="radiogroup"
          aria-label="Design alternatives"
          aria-disabled={answer.readOnly || undefined}
          data-columns={firstPlan.columns}
        >
          {options.map((option, index) => (
            <Fragment key={option.id}>
              {card(option, index, {
                role: "radio",
                "aria-checked": option.id === selected,
                "aria-label": `${option.title}. ${option.description}`,
                tabIndex: index === focusIndex ? 0 : -1,
              })}
            </Fragment>
          ))}
        </div>
      )}
      {overflow && !answer.expanded && (
        <p className="va-options-hint">
          {layout === "focus"
            ? "Scroll the preview to see all of it, or expand the answer for a larger view."
            : "Scroll a preview to see all of it, show one at a time, or expand the answer for a larger view."}
        </p>
      )}
    </div>
  );
}
