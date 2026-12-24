function preference(key, values, render) {
  let value = values[0];
  try {
    const saved = localStorage.getItem(key);
    if (values.includes(saved)) value = saved;
  } catch {}
  const apply = (next = value) => render(values.includes(next) ? next : values[0]);
  function set(next) {
    value = values.includes(next) ? next : values[0];
    try { localStorage.setItem(key, value); } catch {}
    apply();
  }
  apply();
  return { get: () => value, set, apply };
}

export function createTheme(key = "zelu_theme") {
  const media = window.matchMedia("(prefers-color-scheme: dark)");
  const theme = preference(key, ["system", "light", "dark"], value => {
    const root = document.documentElement;
    root.dataset.theme = value;
    root.classList.toggle("dark", value === "dark" || (value === "system" && media.matches));
  });
  const sync = () => theme.apply();
  media.addEventListener("change", sync);
  return { ...theme, destroy: () => media.removeEventListener("change", sync) };
}

export function createScale(key = "zelu_scale") {
  return preference(key, ["md", "sm", "lg"], value => {
    document.documentElement.dataset.scale = value;
  });
}
