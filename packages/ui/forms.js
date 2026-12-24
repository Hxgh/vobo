import { el, button } from "./dom.js";
import { createIconButton } from "./icons.js";
import { createSwitchControl } from "./settings.js";

export function modal(t, key, save) {
  const dialog = el("dialog");
  const body = el("div", "dialog-body");
  const error = el("p", "is-bad feedback");
  error.setAttribute("role", "alert");
  const close = createIconButton({ icon: "close", title: t("close"), onClick: () => dialog.close() });
  const title = el("h2", "", t(key));
  dialog.setAttribute("aria-label", title.textContent);
  const form = el("form", "", el("header", "dialog-header", title, close), body, error);
  form.autocomplete = "off";
  dialog.append(form);
  document.body.append(dialog);
  dialog.onclose = () => dialog.remove();
  const submit = el("button", "button primary", t("save"));
  if (save) form.append(el("footer", "dialog-footer", submit));
  form.onsubmit = async (event) => {
    event.preventDefault();
    if (!save || submit.disabled) return;
    submit.disabled = close.disabled = true;
    dialog.oncancel = (e) => e.preventDefault();
    try {
      await save();
      dialog.close();
    } catch (e) {
      error.textContent = String(e);
    } finally {
      submit.disabled = close.disabled = false;
      dialog.oncancel = null;
    }
  };
  return { dialog, body, title, error, show: () => dialog.showModal() };
}
export function field(parent, title, value, type = "text", required = true) {
  const input = el("input");
  Object.assign(input, { type, value: value ?? "", required, autocomplete: "off" });
  if (type === "number") Object.assign(input, { min: "1", max: "65535" });
  parent.append(el("label", "field", title, input));
  return input;
}
export function select(parent, title, value, options) {
  const input = el("select");
  for (const [id, text] of options) {
    const option = el("option", "", text);
    option.value = id;
    input.append(option);
  }
  input.value = value;
  input.required = true;
  parent.append(el("label", "field", title, el("div", "select-wrap", input)));
  return input;
}
export function toggle(parent, label, initial, change) {
  let checked = initial;
  const sw = createSwitchControl({
    label,
    checked,
    onToggle() {
      checked = !checked;
      sw.setAttribute("aria-checked", String(checked));
      change?.(checked);
    },
  });
  parent.append(el("div", "channel-row", el("span", "grow", label), sw));
  return () => checked;
}
export function confirmAction(t, text, action) {
  const m = modal(t, "confirm_delete");
  m.body.append(
    el("strong", "", text),
    button("button is-bad", t("delete"), () => {
      m.dialog.close();
      action();
    }),
  );
  m.show();
}
