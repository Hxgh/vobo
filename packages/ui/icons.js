const NS = "http://www.w3.org/2000/svg";

const paths = {
  lock: "M5 10h14v11H5zM8 10V7a4 4 0 0 1 8 0v3m-4 4v3",
  smartphone: "M7 3h10a1 1 0 0 1 1 1v16a1 1 0 0 1-1 1H7a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1ZM11 18h2",
  layers: "M3 7l9-4 9 4-9 4zM3 12l9 4 9-4M3 17l9 4 9-4",
  shield: "M12 3.5 5 6.5v5.5c0 4.5 3 7.5 7 8.5 4-1 7-4 7-8.5V6.5L12 3.5Z",
  globe: "M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0ZM3.5 12h17M12 3c2.1 2.5 3.2 5.5 3.2 9S14.1 18.5 12 21c-2.1-2.5-3.2-5.5-3.2-9S9.9 5.5 12 3Z",
  server: "M5 4.5h14a1 1 0 0 1 1 1v5H4v-5a1 1 0 0 1 1-1ZM4 14h16v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1v-5Zm3-6.5h2m-2 9.5h2",
  sliders: "M4 7h6m4 0h6M4 17h4m4 0h8M14 7a2 2 0 1 1-4 0 2 2 0 0 1 4 0ZM12 17a2 2 0 1 1-4 0 2 2 0 0 1 4 0Z",
  refresh: "M19.5 5.5v4.5H15M4.5 18.5V14H9m10.1-4.8A7.2 7.2 0 0 0 6.2 7m-1.3 7.8A7.2 7.2 0 0 0 17.8 17",
  plus: "M12 6v12M6 12h12",
  chevron: "m7.5 10 4.5 4.5L16.5 10",
  copy: "M8.5 8.5h11v11h-11zM5.5 15.5h-1v-11h11v1",
  link: "M10 13a4.5 4.5 0 0 0 6.36.54l2.5-2.5a4.5 4.5 0 0 0-6.36-6.36l-1.43 1.43M14 11a4.5 4.5 0 0 0-6.36-.54l-2.5 2.5a4.5 4.5 0 0 0 6.36 6.36l1.42-1.42",
  unlink: "M10 13a4.5 4.5 0 0 0 6.36.54l2.5-2.5a4.5 4.5 0 0 0-6.36-6.36l-1.43 1.43M14 11a4.5 4.5 0 0 0-6.36-.54l-2.5 2.5a4.5 4.5 0 0 0 6.36 6.36l1.42-1.42M3.5 3.5 20.5 20.5",
  edit: "M15.8 5.2a2.1 2.1 0 0 1 3 3L8.5 18.5 4.5 19.5l1-4Z",
  settings: "M10.325 4.317c.426-1.756 2.924-1.756 3.35 0a1.724 1.724 0 0 0 2.573 1.066c1.543-.94 3.31.826 2.37 2.37a1.724 1.724 0 0 0 1.065 2.572c1.756.426 1.756 2.924 0 3.35a1.724 1.724 0 0 0-1.066 2.573c.94 1.543-.826 3.31-2.37 2.37a1.724 1.724 0 0 0-2.572 1.065c-.426 1.756-2.924 1.756-3.35 0a1.724 1.724 0 0 0-2.573-1.066c-1.543.94-3.31-.826-2.37-2.37a1.724 1.724 0 0 0-1.065-2.572c-1.756-.426-1.756-2.924 0-3.35a1.724 1.724 0 0 0 1.066-2.573c-.94-1.543.826-3.31 2.37-2.37c1 .608 2.296.07 2.572-1.065Z M12 15a3 3 0 1 0 0-6a3 3 0 0 0 0 6Z",
  console: "M4 4.5h6.5a1 1 0 0 1 1 1v13a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1v-13a1 1 0 0 1 1-1ZM14.5 4.5H20a1 1 0 0 1 1 1V10a1 1 0 0 1-1 1h-5.5a1 1 0 0 1-1-1V5.5a1 1 0 0 1 1-1ZM14.5 14H20a1 1 0 0 1 1 1v3.5a1 1 0 0 1-1 1h-5.5a1 1 0 0 1-1-1V15a1 1 0 0 1 1-1Z",
  home: "M4.5 10.5 12 4l7.5 6.5V19a1 1 0 0 1-1 1H14v-5h-4v5H5.5a1 1 0 0 1-1-1v-8.5Z",
  check: "m5 13 4 4L19 7",
  alert: "m21.73 18-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3ZM12 9v4m0 4h.01",
  xCircle: "M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18ZM9.2 9.2l5.6 5.6m0-5.6-5.6 5.6",
  clock: "M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18ZM12 7.5V12l3 2",
  close: "M17.5 6.5 6.5 17.5M6.5 6.5l11 11",
  search: "M11 19a8 8 0 1 0 0-16 8 8 0 0 0 0 16Zm10 2-4.35-4.35",
  activity: "M3.5 12h3.5l2.5-6.5 4.5 13 3-6.5h3.5",
  gauge: "M6.3 17.7a8 8 0 1 1 11.4 0M12 13.2l3.4-4",
  trash: "M4.5 6.5h15M9.5 4h5M7.5 6.5v12a1 1 0 0 0 1 1h7a1 1 0 0 0 1-1v-12M10 10.5v5m4-5v5",
  window: "M4 4h16a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2Zm10 0v4m4-4v4M2 8h20",
  info: "M12 2a10 10 0 1 0 0 20 10 10 0 0 0 0-20Zm0 14v-4m0-4h.01",
};

const iconCache = new Map();

export function icon(name) {
  const key = name === "more" || paths[name] ? name : "server";
  let proto = iconCache.get(key);
  if (!proto) {
    proto = document.createElementNS(NS, "svg");
    proto.setAttribute("viewBox", "0 0 24 24");
    proto.setAttribute("aria-hidden", "true");
    proto.setAttribute("class", "icon");
    if (key === "more") {
      proto.setAttribute("fill", "currentColor");
      proto.setAttribute("stroke", "none");
      for (const cx of ["6.5", "12", "17.5"]) {
        const c = document.createElementNS(NS, "circle");
        c.setAttribute("cx", cx);
        c.setAttribute("cy", "12");
        c.setAttribute("r", "1.35");
        proto.append(c);
      }
    } else {
      proto.setAttribute("fill", "none");
      proto.setAttribute("stroke", "currentColor");
      proto.setAttribute("stroke-width", "1.6");
      proto.setAttribute("stroke-linecap", "round");
      proto.setAttribute("stroke-linejoin", "round");
      const path = document.createElementNS(NS, "path");
      path.setAttribute("d", paths[key]);
      proto.append(path);
    }
    iconCache.set(key, proto);
  }
  return /** @type {SVGSVGElement} */ (proto.cloneNode(true));
}

/**
 * Update an icon button's icon(s) and accessible tooltip/label.
 * @param {HTMLButtonElement} btn
 * @param {keyof typeof paths | "more"} name
 * @param {string} title
 * @param {boolean} [dropdown]
 */
export function setIconButton(btn, name, title, dropdown = false) {
  const nodes = [icon(name)];
  if (dropdown) {
    const caret = icon("chevron");
    caret.classList.add("dropdown-caret");
    nodes.push(caret);
  }
  btn.replaceChildren(...nodes);
  btn.title = title;
  btn.setAttribute("aria-label", title);
}

/**
 * Unified icon button component shared across all Zelu surfaces.
 * @param {{
 *   icon: keyof typeof paths | "more",
 *   title: string,
 *   label?: string,
 *   variant?: "solid" | "ghost",
 *   size?: "sm" | "md" | "lg",
 *   tone?: "default" | "accent" | "muted",
 *   dropdown?: boolean,
 *   active?: boolean,
 *   spinning?: boolean,
 *   className?: string,
 *   onClick?: (event: MouseEvent) => void,
 * }} opts
 */
export function createIconButton(opts) {
  const btn = document.createElement("button");
  btn.type = "button";
  const variant = opts.variant === "solid" ? "solid" : "ghost";
  const size = opts.size === "lg" ? "lg" : opts.size === "sm" ? "sm" : "md";
  const classes = ["icon-btn", variant, size];
  if (opts.tone === "accent") classes.push("accent");
  else if (opts.tone === "muted") classes.push("muted");
  if (opts.dropdown) classes.push("dropdown");
  if (opts.active) classes.push("is-active");
  if (opts.spinning) classes.push("spinning");
  if (opts.className) classes.push(opts.className);
  btn.className = classes.join(" ");
  setIconButton(btn, opts.icon, opts.title, !!opts.dropdown);
  if (opts.label) btn.setAttribute("aria-label", opts.label);
  if (opts.dropdown) {
    btn.setAttribute("aria-haspopup", "menu");
    btn.setAttribute("aria-expanded", "false");
  }
  if (opts.onClick) btn.addEventListener("click", opts.onClick);
  return btn;
}

const KAN_BARS = [
  [8, 9, 20, 10],
  [36, 9, 20, 10],
  [8, 27, 48, 10],
  [8, 45, 20, 10],
  [36, 45, 20, 10],
];

/**
 * Pure Kan (☵) geometric brand mark.
 * @param {"idle" | "connecting" | "ready" | "active"} [state]
 */
export function brandMark(state = "active") {
  const svg = document.createElementNS(NS, "svg");
  svg.setAttribute("viewBox", "0 0 64 64");
  svg.setAttribute("fill", "currentColor");
  svg.setAttribute("aria-hidden", "true");
  svg.setAttribute("class", "brand-mark");
  svg.setAttribute("data-state", state === "ready" ? "active" : state);
  for (const [x, y, width, height] of KAN_BARS) {
    const rect = document.createElementNS(NS, "rect");
    rect.setAttribute("x", String(x));
    rect.setAttribute("y", String(y));
    rect.setAttribute("width", String(width));
    rect.setAttribute("height", String(height));
    svg.append(rect);
  }
  return svg;
}

/**
 * Brand mark state controller (idle dimmed / connecting pulse / active solid).
 * @param {"idle" | "connecting" | "active"} [initialState]
 */
export function createTrigram(initialState = "idle") {
  const el = brandMark(initialState);
  let state = initialState;

  /**
   * @param {"idle" | "connecting" | "active"} nextState
   * @param {boolean} [_instant]
   */
  function setState(nextState, _instant = false) {
    if (nextState === state) return;
    state = nextState;
    el.setAttribute("data-state", nextState);
  }

  return {
    el,
    setState,
    destroy() { el.remove(); },
  };
}
