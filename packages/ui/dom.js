export function el(tag, cls = "", ...children) {
  const node = document.createElement(tag);
  if (cls) node.className = cls;
  node.append(...children);
  return node;
}

export function button(cls, label, action) {
  const node = el("button", cls, label);
  node.type = "button";
  node.disabled = !action;
  if (action) node.addEventListener("click", action);
  return node;
}
